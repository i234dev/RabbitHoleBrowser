# Changelog

Release notes, newest first. Up to 0.2.64 they were kept in the status
section of the [README](README.md); they are reproduced here unchanged,
grouped under one heading per version. Each measurement keeps the date,
corpus and conditions given in its linked record; older figures are
historical and are not refreshed.

## 0.2.88

Adverts and other frames embedded from another site that stayed blank now show
their content. Some put their whole document in the name of the frame, which was
cut, or write it from a script in the head, which lost it. A frame also gets the
margins that the page asks for it, so its content no longer starts 8 pixels too
far to the right and down with its edge cut off. A frame keeps its name when it
goes on to another document, and a page with a long `Content-Security-Policy` no
longer has all its frames from other sites blocked.

The box that says that a frame did not start, for want of a process, stays under
what the page keeps above the frame, such as a fixed bar or a menu. When a frame
is not loaded, the console says why.

Pages that show clouds of 3D points draw them. WebGL 1 has depth textures, float
and half-float render targets and blending into them, and the vertex arrays and
gradient lookups that it already offered now work.

For agents that use the MCP server, `--tools` offers only the tools that it names,
for a shorter list: `rabbithole mcp --tools open,find,read,snapshot,click`. A tool
left out cannot be called, and replies do not advise it. The other tools keep all
their abilities; see [Choosing the tools](docs/AI_INTERFACE.md#choosing-the-tools).

JavaScript: an inherited property could be read or set wrongly after a garbage
collection. And when the first script to run on a page was that of a frame, the page
could stop working properly after that frame was removed.

Files that you download on Windows and macOS carry the mark of a download, so the
system checks them when you open them. The Windows build now states its minimum
system: Windows 10 version 1607 or later, x64. It is tested on Windows 11. On an
older one a message says why it does not start.

This version also includes security repairs.

### Changes to be aware of

- An advert that stayed blank before uses memory, processor time and data now. A
  test page with two of them takes about 95 MB more on a Galaxy S8 (1 January
  2027).
- On Android a page can still show that the process limit was reached, and some
  frames can stay blank for other reasons.
- Clouds of points are drawn without the graphics processor. One of 500,000 points
  takes about two seconds for each picture on a Galaxy S8 and about three on an A50,
  and the "Page not responding" notice can appear.
- Speedometer 3.1 is about 1 % slower than in 0.2.87: 0.9 % on macOS, 1.2 % on Linux
  and 0.5 % on Windows.

## 0.2.87

A finger or the wheel scrolls what is on top at that point. A menu that hangs
from the header of a page now scrolls, where before the page behind it moved or
nothing did. Overscroll and pull to refresh follow the same rule.

On Android, parts of a page that change while you scroll, such as adverts and
embedded videos, blank out less often when you drag the page. In a strong flick
they still can. Each part keeps its last picture until the new one is ready.

Text that appears with a transition no longer stays hidden. An element could
keep the colour or the visibility that its container had half way through a
transition, so some headlines never showed. Elements inside one that gets
`display: none` stop their transitions and animations, and an animation starts
again when they are shown.

Tables with a caption and collapsed borders apply their margins, position,
opacity and transform once, not twice. Thumbnails in encyclopedia articles stay
inside their frame.

When you scroll inside a frame, its document gets the `scroll` events and not
only `scrollend`.

A flick over a carousel that snaps fires `scrollend` once, when it stops.

For agents that use the MCP server, a table row with links is shown as a row, a
match in a data table comes with its whole row and its empty cells, and `find`
can look for tables. Text that a page keeps at `opacity: 0` until one scrolls to
it can be read, and is marked as not visible yet. The reply to an action says
when a control becomes enabled. `read` no longer waits for the answer to a
beacon.

### Changes to be aware of

- Parts of a page can still blank out for a moment in a strong flick on Android.
- Some adverts and other frames embedded from another site stay blank, or show
  that the process limit was reached on Android.
- A page that runs a colour transition over thousands of elements needs more work
  for each frame: with 5,000, 8.9 ms instead of 7.6 in a page made to measure it.
- An agent that reads a page can now receive text at `opacity: 0`, which a person
  does not see at that moment. The mark says so.
- Some heavy pages can still stop answering for several seconds on phones like the
  Galaxy S8 and A50.
- Elements that a page removes from its document can stay in memory for as long as
  the page is open.

## 0.2.86

Long and heavy pages hold up a phone less. When a page changes one element, the
browser restyles only what that change can reach; on some sites it did the whole
page again, several times. Scripts that arrive together run one after another
with room in between for your finger and for painting. A translucent frame that
uses filters is painted with half the work, and textures and pictures reach a
canvas or WebGL faster. On the front page of a news site from the United States,
the time under the "Page not responding" notice went from 8.1 to 0.3 seconds on a
Galaxy S8 (12 loads of each version) and from 10.7 to 0.2 seconds on a Galaxy A50
(7 loads of each), medians, 30 December 2026. A shoe shop went from 2.4 to 0.7
and from 4.3 to 2.5 seconds. Other sites gain little or nothing: one demo shop
stayed at 2.6 seconds on the A50, and a page whose own script works for four
seconds did not change. These figures come from test builds of this version.

Remove intrusive overlays, in the menu, takes away what covers a page and stops
you from reading it: walls that ask you to install an app, sign up or answer a
notice. It also frees the scrolling that the page had blocked. The notice that
follows has an Undo button, and the menu can show again what was removed.
Payments and sign-ins are never removed, nor a box where you typed something or
a menu you opened yourself. When something was removed you can choose Always on
this site. The browser then hides it on each visit, and Settings lists the sites
and rules, which you can delete, export and import. Nothing is removed until you
ask for it.

Pages with many videos in a list play them on Android. A phone has few video
decoders, and each video kept one even when it was stopped and out of view, so
the fifth never started. One that is out of view now lends its decoder to one
that you can see. A video that waits for a tap shows a play button. In files
made of fragments, moving to another place shows its picture at once.

Galleries built from nested web components have the right margins and place. A
`::slotted()` rule applies through every slot that an element is handed on to,
and components that share style sheets keep each one's own order. A flick over a
carousel that snaps lands ahead, in the direction of the finger, and stops at
the areas marked `scroll-snap-stop: always`. Pictures and backgrounds in a strip
that a transform moves load as they come into view.

`childNodes` is a live list, as the DOM standard says. Some shops and other pages
built from templates stayed blank without it. XPath finds names with capital
letters in documents parsed as XML.

Text that is already on the screen no longer disappears for a moment while a page
loads its web fonts again or adds another weight. Only text whose own font is
still on its way waits for it.

Small background pictures of inline elements, such as icons, appear also when the
page adds them or changes their class after it has loaded.

The arrows, Home, End, Page Up and Page Down move the caret in every editable
text, also in the fields of frames, with Shift to select and the modifiers of
each system. The caret and the selection are drawn in the right place in text
that runs from right to left.

On Android, Back closes a dialog or a pop-up of the page first and does not leave
the page. A page cannot hold Back for ever. Coming back to the browser with many
tabs open no longer waits for the other tabs to free memory.

Bookmarks can be imported by pasting addresses or the text of a bookmarks file.
On Android they can be exported to the Downloads folder, and the PDF of a page
is saved there too.

For agents that use the MCP server, `read` keeps the spaces of the page, so that
a quotation can be copied exactly, and keeps the levels of nested lists, the
captions of tables and the state of switches. The options of list boxes and menus
that a site builds by itself can be found and clicked. The ref of a heading reads
its whole section, and a long article takes one or two calls. Replies repeat
less: 14 scripted tasks took 16 % fewer tokens than with 0.2.85 (30 December
2026). That is the text of the replies, a small part of what a model is billed.

Memory held by the canvases of frames that a page removed is given back sooner.
Each message of a WebSocket or an `EventSource` has its own time budget, so a
burst no longer loses the last ones. A press just after a player leaves full
screen is kept for up to three seconds.

This version also includes security repairs.

### Changes to be aware of

- Removing overlays only hides them. It does not bring content that the site did
  not send. A cookie notice that you remove this way stays unanswered, and is not
  removed by itself on later visits.
- An overlay can stay if it holds a payment or a sign-in, or if the browser cannot
  tell what it is. Some sites may lose something useful: Show removed overlays
  brings it back.
- With more than four videos in view on a phone, those that find no decoder wait
  with a play button. A video without sound can stop while it is out of view.
- When all places for frames of other sites are taken, a frame in a tab behind can
  close to make room for one in the page in front. Text typed in it can be lost.
- A page served over https no longer shows pictures that `srcset` or `<picture>`
  ask for over http, nor http pictures and media from a bare IP address.
- Escape and Back can close a dialog that a page tries to keep open.
- Adding many children to an element while a script holds its `childNodes` list
  costs about 17 % more in a loop made to measure it.
- Speedometer 3.1 is 0.6 % slower than 0.2.85 on Windows and 0.3 % slower on
  Linux. On macOS the difference is within the noise.
- Some heavy pages can still stop answering for several seconds on phones like the
  Galaxy S8 and A50.
- Elements that a page removes from its document can stay in memory for as long as
  the page is open.

## 0.2.85

On Android you can write with the on-screen keyboard in every editable place
of a page: ordinary fields, editors, documents in design mode and the fields of
frames. Composed words, suggestions and accents reach the page with the events
it expects, and a thin line marks the word being composed. The browser gives
the keyboard no text of a password field and asks it to learn nothing from one,
or from a private window.

A long press on a text field offers Paste, and Select all, Cut and Copy when
they apply. The browser reads the clipboard when you choose Paste. The sliders
of a page follow the finger along their track; a swipe across one scrolls the
page.

Pull a page down from its top and let go to load it again. If you push it back
up before letting go, nothing happens. A page that handles the gesture itself
keeps it.

A link to another app, such as a mail address, a telephone number or an
`intent:` address, can open that app. It takes a press, and a question that
names the site asking. If the app is missing, the browser can open the
fallback page of the link or offer to look for the app in the store.

New private window, in the Android menu, opens a window with a profile of its
own that is deleted when you close it. Its pages stay out of screenshots and of
the picture in the recent apps. Each download asks before it leaves the
private window.

A page without a `viewport` tag is laid out 980 CSS pixels wide on a phone and
shown whole. The text of its wide columns grows so that it can be read, and a
double tap fits a column to the screen. Turning the phone, reloading and going
Back keep the zoom.

After a fault that ends the whole browser, Android can open it again with your
tabs. If it fails again before you touch it, the browser opens its home page
and leaves the tabs waiting. A private window does not come back.

Starting with the screen off no longer loses the saved tabs. On two phones
0.2.84 lost them in 10 of 10 starts of that kind and a build of this version in
none of 10 (29 December 2026). When Android brings back the browser after
ending it, the link that first opened it does not open a second time.

On Android 8 and 9 a download asks for both storage permissions it needs. If
the public folder cannot be written, the file stays in the folder of the app.

A public HTTPS site has to ask before it reaches your local network or a
service on your own device. The question appears only when something answers at
that address, except in a private window, where it always comes first. You can
answer Not now, Block or Allow, and change it later in Settings. An address you
type yourself opens without a question. A site served over plain HTTP cannot
ask, and does not get there.

A link in a frame of another site can take the whole tab to a new page when you
press it. A frame with a `sandbox` attribute needs the permission for that. A
sandboxed frame without `allow-same-origin` now loads in a process of its own,
apart from the pages of its site. A text field that reaches the edge of a frame
of another site takes what you type. Under a toolbar whose height is not a
whole number of pixels, such a frame is no longer one pixel too low.

The frames a page removes give back their memory while the page stays open. On a
page of ours whose own frames change every 2 seconds, 0.2.84 ended before 5
minutes on a Galaxy S8. This version was still running after 8, using 468 MB
there and 316 MB on a Galaxy A50 (one run on each phone, 30 December 2026).

Pictures with `loading="lazy"` in a strip that scrolls sideways load as you
reach them; before, those beyond the first few stayed empty. An empty inline
element has a place on the page, so an `IntersectionObserver` that watches one
is told when it comes into view. Endless lists and carousels that wait for that
mark load the rest of their contents.

`url()` accepts `cross-origin()`, `integrity()` and `referrer-policy()` for
images, masks, cursors, SVG filters and imported style sheets, as it did for
fonts. An address in a nested style sheet is resolved against the sheet that
contains it.

A tab shows the new title when a script changes only the title. A blank frame
that a script inserts keeps its window, so widgets that write into one can
load. Boxes with a percentage width and an aspect ratio get their size right
inside flex containers. A table or grid with relative offsets inside columns,
and lines with a fractional height, no longer depend on the layout before.

A press just after an embedded video leaves full screen waits for the page to
be back instead of getting lost. Reading the `length` of an array no longer
picks up a property inherited from a live list.

Pages with large layers keep less memory between paints. The thread that
prepares rows ahead of a scroll rests while nobody scrolls. On desktop, a page
that uses little memory but allocates a lot can run for longer between
collections.

### Changes to be aware of

- On Android, pages without a `viewport` tag look different from 0.2.84: wider,
  and smaller until you zoom in. On them a single tap waits briefly for a
  possible second one.
- A page that talks to a device of your network, such as a dashboard on a
  public address, shows a question the first time. After Not now three times
  the site is not asked about again until the browser restarts; Settings can
  still allow it.
- The first visit to a site after the update may download again what the
  browser had saved from it.
- With a proxy, the browser does not look up names itself, so the question
  about the local network may not appear.
- A sandboxed frame without `allow-same-origin` has no cookies and no storage.
- Frames inside such a sandboxed frame are not loaded and stay empty.
- The number of sandboxed frames open at once is limited, more so on Android.
  One that does not fit waits for a place, and stays empty if none comes.
- Elements that a page removes from its document can stay in memory for as long
  as the page is open. A page that replaces its contents all the time still
  grows.
- A worker that stops after heavy work may keep part of its memory while its
  page stays busy.
- Private windows on Android do not come back after the browser is closed or
  ended by the system.

## 0.2.84

On Android you can pinch to zoom and move around the page with two fingers.
On a wide page laid out for a desktop, double-tap a block of text to zoom
in on it. Double-tap again to zoom out. Turning the phone keeps your
place. Going Back or reloading a page can restore both the zoom and the
scroll position.

The browser follows Android's light or dark theme as it changes. To keep
the same theme, choose Light or Dark in the menu or in Settings. Pages
that offer a dark theme pick up the same preference through
`prefers-color-scheme`. Once you dismiss the keyboard, opening the tab
list keeps the keyboard out of the way.

A drag handle on a row of a list no longer holds up a swipe on the other
rows. While a long script runs, a separate thread can draw the rows you
scroll to. When a header sticks to the top of the screen, the browser
keeps the tiles it already drew. A blurred header shows what moves under
it as you scroll. Fixed and sticky boxes are drawn where they belong after a
jump in the page.

A tab that goes out of view on Android can keep a picture of the visible
part of the page and give its tiles back. With many tabs open, that leaves
more room to draw the one in front. The browser also responds to requests
from Android to free memory long after the app went into the background.
It discards background tabs in steps, not all at once, and keeps those
where you typed something or that play sound. What you typed in a form
can come back when you return to it with Back or Forward, or when a
discarded tab loads again.

Switching to another app after scrolling a long page no longer ends the
browser on Android. In a test that repeats those steps on one phone, 0.2.83
ended in 3 of 10 runs and this version in none of 20 (28 December 2026).

The browser can request style sheets, scripts and important images as the
HTML arrives. It fetches imported modules in the background. An `async`
script can run while a deferred script is still on its way. When you
follow a link, the process for the next page can start while the browser
waits for the response. Cancelling a request frees its connection slot
even if the server has yet to reply.

Text can appear while a web font is still loading. On a test page where
two font requests never got an answer, first paint went from 15.1 s to
0.18 s (two development builds, 27 December 2026).

On pages that change often, the browser reuses measurements of table cells
and flex items. It can keep the boxes of unchanged rows when rebuilding a
list. Changing a CSS custom property restyles the elements that use it.
The JavaScript compiler handles more operations on typed arrays, generators
and async functions in native code. A completed `await` can release the
JavaScript environment of a page you left.

A page waiting for data can sleep until the data arrives. In a macOS test
with a pending `fetch`, the page process went from 84 wakeups per second
to 0 with the tab in front and from 8 to 0 with it hidden (development
builds, 26 December 2026). Pausing a video lets
the decoder sleep. The browser closes the audio output after a period with
nothing playing.

In a multiline text field, taps, arrow keys and text selection now follow
the lines on screen. Clicking inside an empty editor puts the caret where
you can type. Arrow keys work in radio groups and closed drop-down lists.
Hidden form fields stay hidden even when a style rule applies to all inputs.
Dates and numbers formatted without an explicit locale use the browser's
language.

Code written in an HTML attribute such as `onclick` or `onload` finds the
members of its element, of its form and of the document by name. A shop that
waited for ever behind a loading picture now finishes loading. A product
list, icons and a header that were missing on other shops appear.

A window opened by a click appears even when the page was busy and heard of
the click late. After you leave full screen on a busy page, its button works
again. An image from the cache has its size as soon as it says it is complete.

Large embedded pages that used to come up blank can now fit on screen
at a lower resolution. More frames with a transparent background show the
page underneath. Images created from a page's own `blob:` URLs work in
backgrounds and masks. Icons missing from some style sheets and SVG
drawings appear again.

On desktop, generic font families such as `serif` and `sans-serif` use the
system fonts. On macOS, `system-ui` uses San Francisco. Text can balance
around floats without splitting a word to even up the lines. A title with
tight letter spacing can fit without losing its last letters to an ellipsis.

CSS transitions can start when an element first appears with
`@starting-style`. A box can stay on screen during an exit transition
with `allow-discrete`. Nested flex containers keep percentage heights,
and tables share the width of cells that span several columns.

Canvas paths stay in native code as you add to them. The software WebGL
renderer can generate mipmaps for floating-point textures again when
linear filtering is enabled in a WebGL 1 context.

If you go Back to a slow page and open Reader view before it arrives, the
new history entry follows the page still on screen. The loading line stays
on when the previous page finishes while the next one is on its way.

### Changes to be aware of

- On pages with double-tap zoom, a single tap waits briefly for the next
  tap. On Android a `touchmove` listener added by the window or document
  as the finger goes down may arrive too late to stop a swipe.
- Escape keeps the text and focus in an ordinary field. In a search
  field it clears the text.
- A vertical slider follows a drag up and down. A drag across it no longer
  changes its value.
- A click follows the address the link has after its click handlers run.
  On a fragment navigation, `popstate` sees the previous `:target`.
- A frame waits for earlier scripts that block the parser. The window's
  `load` event waits for scripts inserted during loading and their imports.
  A module script whose import cannot be fetched fires `error`.
- `document.currentScript` still refers to a classic script during the
  microtasks that run as it finishes. In a module it is `null`.
- `document.getElementsByName()` returns a live `NodeList`. Removing a
  matching element while walking the list changes it immediately.
- In quirks mode some CSS lengths can be written without a unit. This
  also applies to `@supports` in a quirks mode sheet.
- Media query lists report changes after the window's `resize` handlers,
  in the order the lists were created.
- Setting the width or height of a canvas resets its drawing state at
  once. A style set just after the resize applies to the next draw.

### Known costs

- Reading `childNodes.length` over and over in a script takes about 48 % more
  instructions than in 0.2.83. A text that changes while the page scrolls
  takes about 8 % more, spent on having rows ready to show.
- An event handler written in an HTML attribute that calls global functions
  many times takes up to 89 % more instructions in a test loop.
- On Android, opening a page again after all the tabs of its site were hidden
  for a while may have to decode some large images again.
- On one Android test phone, returning to the browser with 35 tabs open
  took 256 and 371 ms in two runs, against 213 and 231 ms in 0.2.83, which
  had dropped its background tabs by then. This version kept them.
- On a Mac, more of the garbage collector's work now falls while a page runs
  scripts and less while the next page loads. In Speedometer 3.1 some
  workloads are slower than in 0.2.83; the benchmark record lists each of
  them.
- `url()` with request modifiers, such as `integrity()` or `cross-origin()`,
  is supported only in `@font-face`. Elsewhere, what it names is not loaded.

## 0.2.83

Navigation: a link to a file, or to an address that answers 204 or 205, no
longer takes away the page you are on. A page of another site replaces the
current one only when it arrives; until then the tab keeps its page and input.
A tab opened for a link closes when only a download comes of it.

Android: on returning to the app the page in front shows its last picture at
once, even while it is busy. On a Galaxy S8, returning to a busy test page
showed an empty page for 9.0 to 9.4 s without this change and the page from
the first frame with it (three runs each). Keeping the picture costs about
8 MB while the app is hidden. When another page has taken its place meanwhile,
the picture of the last one no longer stays on show under the new address.
The loading line costs less: on a Galaxy S8 with
a page that takes 15 s to come, the UI process needs 13.2 % of a core instead
of 18.8 %. A swipe that the system reports only when it ends is no longer
taken for a tap, and a download no longer redraws the screen while its
progress shows no change.

WebGL: canvases out of sight are drawn only when they are read or come into
view, only the changed parts are painted, and large draws use several cores.
On a Galaxy S8, against 0.2.82, a heavy WebGL page showed 89 picture changes
in 45 s of dragging instead of 56, with 19 % more processor time, and its
visible load took 14 s instead of 17 to 19 s (three runs each). On local test
pages the renderer's processor time in 60 s fell from 47.5 to 14.6 s with the
canvas out of view; with it in view it rose from 152.7 to 160.8 s, with about
16 % more pictures. A fast gesture over a scrolling box with a slow frame no
longer freezes the tab.

Performance: a change to the children of an element restyles only the siblings
that a rule can match, `document.cookie` is answered without asking the browser
each time, style sheets are split in native code for `cssRules`, and element
rectangles, `document.forms` and similar lists do less work. On a Galaxy A50,
a heavy shop page showed the "not responding" bar in one of five loads, against
five of five with 0.2.82, and its cookie window came after 17.0 s instead of
21.3 s (medians; live page, a build made before the release was complete).
Swipes on that page did not answer sooner. A script that rebuilds a long list
many times while the page loads no longer stalls in our own paint timing.

Styles after a change to the page: a random comparison of partial restyles with
full ones found and repaired cases that 0.2.82 also got wrong: `:default`,
`:valid`, `:invalid` and `:indeterminate` when another control comes or goes,
`:has()` with a subtree emptied before it was moved, `content: attr()` after the
attribute changes, and letters taken twice by `::first-letter`.

CSS: custom properties that are not registered can be animated; `text-size-adjust`,
`color-scheme` and `forced-color-adjust` can be read and animated; widths,
margins and insets of pseudo-elements are reported in pixels; and values and
selectors that Chrome rejects are rejected here too. Script changes that needed
a reload to show are drawn at once. An SVG image with zero width or height
keeps the ratio of its `viewBox` again (0.2.82 had lost it).

Scroll snap: after a scroll with the wheel, a
finger or the scrollbar, a snap container settles on its nearest snap position
and the page gets one `scrollend`. A smooth scroll by a script glides to its
snap position, and a layout change does not snap while the user scrolls.

Layout: the document scrolls to where
transforms put its boxes. A box moved back onto the page no longer leaves empty
room to scroll, and one moved below the end can be reached.

Frames: a frame of the same site that has no background shows the page under
it, instead of a white box. On a Galaxy S8 a chat button or a still frame costs
the same as before, a small animated one 8 % more processor time per picture,
and a large one full of moving translucent boxes takes 1.55 to 1.75 times as
long per picture. Such a frame is painted twice, except on a screen at scale 1
when its element has a plain background color of its own. Frames of other sites
are still opaque.

Fixes: closing or stopping a page silences it at once when its process has no
other tab; going to a fragment respects `scroll-margin-top` and
`scroll-padding-top`; a page opened far down shows the icons of its sticky bar;
and `Sec-Fetch-User` is sent only for frame navigations the user asked for.

Speed: Speedometer 3.1 against 0.2.78, the last release measured before this
one, is 1.2 % faster on macOS, 1.2 % slower on Linux and
1.7 % slower on Windows (medians of 20 pairs). Against 0.2.82 this release is level on
Linux and slightly faster on macOS; Windows was not compared with it. The [record](docs/benchmarks/speedometer-2026-12-26-v0.2.83.md) has the
conditions, the causes known and what one stalling workload adds on macOS.

### Changes to be aware of

- `pagehide` and `unload` run when the next document is there, not when the
  navigation starts. A navigation that brings no document leaves the page as it
  was.
- While a load that the page started is pending, the address field keeps the
  address of the page on show.
- The `load` event can come in a turn of its own after a long task.
- Several queued scroll steps over a scrolling box give one `scroll` event.
- `document.forms`, `images`, `links`, `anchors`, `scripts` and `embeds` are
  each one live object.
- A script that sets a CSS value that Chrome rejects, such as a margin of `10`
  without a unit, now leaves the old value.
- A second keyword of the same kind in the `animation` shorthand is taken as
  the name of the `@keyframes`, and a string names them too, even `"none"`.
- A page with an endless loop of large WebGL draws is still stopped, but it
  uses much more processor time until then. On a phone of 2017 with eight
  cores it was stopped after 27 s with 120 s of processor time, and after 54 s
  with 142 s when the phone was hot (0.2.82: 35 to 41 s, and 30 to 36 s of
  processor time).

## 0.2.82

Sign-in: a sign-in that goes through a site with a service worker and then
returns to another site no longer ends on an error page. 0.2.80 and 0.2.81
did the same.

Stored files: a page that keeps a copy of a network response
(`response.clone()`) in Cache Storage stores its whole body again. 0.2.81
stored such copies empty, which left icons black or files missing on the next
visit. Empty entries it left behind are dropped once and asked for again.

Windows and tabs: a page can no longer open a tab without a press of the user;
a small notice offers to open it. Tabs a page opens come to the front, and
Back closes them. Escape and Back always leave full screen. The "not
responding" bar comes by itself, and closing or stopping a page ends its
scripts within seconds.

Android: on a Galaxy S8 scrolling shows far fewer blank areas; heavy pages can
still show them while they load. Frames of other sites follow the finger, and
the launch screen stays until the first picture. Pages with many sticky or
fixed boxes appear. An idle page no longer wakes the processor about ten times
a second.

Performance: a page with 3D boxes repaints only what changed. A fixed bar with
a backdrop filter is not blurred again while nothing changes. Pages with many
listeners, observed elements or frames do less work after each step, and an
idle frame that waits for a font or style sheet receives it and lets the page
rest. Responses a page has finished with are released; they stayed in memory
until the page was closed.
On a recorded shop page the processor time up to ten seconds after the load
fell from 7.67 to 5.74 s on an Apple M3 Pro; the load itself takes as long as
before, and so do small pages
([record](docs/benchmarks/page-load-2026-12-25-v0.2.82.md)).

CSS: `border-shape`, `background-blend-mode`, `shape-outside` with images, line
clamping, scroll markers and buttons, `content-visibility: auto` with skipped
layout, scroll snap events, smooth scrolls that glide in boxes with scroll
snap, and table rows, grid rows, margins and decorations across columns.
Keyframes may use `var()` and `env()`, also in `Element.animate()`; they had
no effect before. A timing function inside a keyframe applies to its interval.
On the official CSS tests, measured against the published 0.2.81 on the same
machine, the named assertions passing rose from 95.85 % to 97.22 % and the
CSS visual reftests from 84.06 % to 85.57 %
([record](docs/benchmarks/wpt-css-2026-12-25-v0.2.82.md)).

Origins: `Cross-Origin-Resource-Policy` is honoured. `importScripts()` loads
scripts of other origins without CORS and follows the
`Content-Security-Policy`. Errors of scripts of another origin stay muted when
they happen later. The clipboard in frames follows the permissions policy.

Fixes: `load` and `error` events of images that arrive very early, canvases
drawn before they are inserted, animated pictures that come into view on an
idle page, links that name a frame anywhere in the page, and answers a service
worker builds from its own stream.

### Changes to be aware of

- `window.open()` without a press returns `null`.
- A sandboxed frame with `allow-top-navigation-by-user-activation` may move the
  top page only after a press.
- A worker script of another origin needs a JavaScript MIME type.
- A timing function inside a keyframe is followed, so some existing animations
  move differently.
- A `clip-path` whose shape has a position of three values, such as
  `circle(at right 10px top)`, is ignored, and `background: red text` colors
  only the text, as the specifications ask.
- Borders are rounded down to whole device pixels, but never below one.
- `DOMContentLoaded` can come later on a page with a costly SVG picture.
- Known problem: an `<img>` of an SVG with `width="0"`, a height and a
  `viewBox` that gets its width only from CSS is shown too low.
- A page receives an answer that a service worker builds from its own stream
  only once the stream has ended, up to 32 MiB.

## 0.2.81

This is mainly a security release; updating is recommended.

Origins: the browser process keeps its own record of the document in each
tab and frame, and requests take their client, cookies, `Origin`, `Referer`
and `Sec-Fetch-Site` from it instead of from what a page or its renderer
reports. The pixels of images and videos of another origin stay unreadable
in 2D canvas, WebGL and `ImageBitmap` unless their server allows it, and so
do the rules of style sheets and the timing details of resources. Opaque and
`file:` documents share no storage. Messages between documents, stored
responses and `CryptoKey` objects use native records. Module scripts are
fetched with CORS, errors of scripts of another origin are muted, and
`integrity` is checked for scripts in markup too. The `sandbox` directive of
a `Content-Security-Policy` response header applies to its document. A
navigation follows the referrer policy of the link that started it and sends
the current address of the document.

Agents: the MCP server and the agent mode refuse loopback and private
addresses and local files unless `--allow-local` or `--allow-file` is given.

Web platform: `WebAssembly.Module` objects can be posted between documents
and workers of one agent cluster. Links and `window.open()` in a frame of
another site open a tab for a press on the frame. `sessionStorage` lasts for
the life of its tab, across navigations and process changes, with limits per
tab and overall; filling a storage area no longer takes quadratic time.
A scroll that `overscroll-behavior` contains no longer moves the page, and an
iframe loads again when its `src` is set to the same address.

CSS: multi-column fragmentation, vertical writing modes, `initial-letter`
beside floats, anchor positioning with pseudo-elements, nested view
transition groups, and `getAnimations()` with pseudo-elements.
On the official CSS tests, measured against the published 0.2.80 on the same
machine, the named assertions passing rose from 95.56 % to 95.85 % and the
CSS visual reftests from 83.44 % to 84.06 %
([record](docs/benchmarks/wpt-css-2026-12-24-v0.2.81.md)).

Performance: the built-in scripts of a page are compiled from their first
parse, style sheets without imports are read once, and threads that load side
by side no longer wait for one memory counter. On an Apple M5 the median time
to the load event fell on all four local test pages against 0.2.80, for
example from 54.9 to 45.0 ms for a nearly empty page, from 63.2 to 54.3 ms
with 150 subresources and from 146.3 to 139.7 ms with 20 frames
([record](docs/benchmarks/page-load-2026-12-24-v0.2.81.md)). Canvas memory has
a budget, and `createImageBitmap()` of a large source is much faster.

Fixes: pages that lost all their scripts, pages left blank while a style
sheet loaded, half-pixel differences in repainted tiles, the alternative text
of image buttons, and the wording of the bar after an unexpected exit. On pages
with many layers, a fixed bar that changes while the page is scrolled is shown
with its new content.
Android no longer lists private windows, which it cannot open.

### Changes to be aware of

- Images, video posters, masks and scripts requested with CORS and refused by
  their server are not shown or run. Two `Access-Control-Allow-Origin`
  headers count as a refusal.
- With site isolation, a frame whose response sandboxes it into an opaque
  origin shows "Opaque frame blocked".
- `localStorage` of `file:` pages starts empty, and such pages cannot read
  back the pixels of local images.
- Errors of scripts of another origin read "Script error.", and detailed
  Resource Timing values need a valid `Timing-Allow-Origin`. `link.sheet` is
  null until the sheet has loaded.
- `pushState()` to an address the document may not take, and storage in opaque
  documents, throw `SecurityError`.
- `sessionStorage` belongs to one tab; new and restored tabs start empty.
- A worker script may not redirect to another origin.
- `structuredClone()` and `postMessage()` throw `DataCloneError` for promises,
  weak maps, host objects and `SharedArrayBuffer`. `Cache.put()` rejects
  bodies over 16 MiB.

### Known limits

- On a Galaxy S8 a nearly empty page uses 2.6 MB more memory than in 0.2.80
  (200.8 MB against 198.1 MB for all processes, mean of five runs).
- With site isolation, a frame of another site that is larger than the window
  and covers more than 3 million device pixels stays empty.
- `BroadcastChannel` does not reach other documents.
- A click on a link whose target names a frame navigates the whole page.
- A frame whose sandbox would have to pass to a new tab opens none when it is
  in another process.
- The `load` or `error` event of an image can be delivered before an
  earlier external script has run, so a handler set there misses it.
- `importScripts()` in a worker loads a script of another origin only when its
  server allows it with CORS. For a `data:` worker every server is another
  origin, now also in headless and agent mode.
- A canvas drawn outside the document and inserted in a later task stays
  blank until it is drawn again.
- The limits listed for 0.2.80 that concern service workers, CSS 2 counters
  and the Galaxy S8 repaint still apply.

## 0.2.80

CSS: view transitions now build and paint their pseudo-element tree
(`::view-transition`, groups, image pairs, old and new images) with the
user-agent and author rules, animate the groups, order them by paint order
and honour `object-fit`, `object-position` and `object-view-box` on the
images. New properties: `baseline-shift`, `initial-letter` (drop, raised and
sunken caps, reported in `@supports`), `text-box`, `text-box-trim` and
`text-box-edge`, and `baseline-source`. `calc-size()` is resolved in
intrinsic widths, minimum and maximum sizes, flex minimums and ratio heights.
Grid track sizing follows the specification more closely (growth limits,
flexible tracks, spanning items, safe alignment, orthogonal items). Anchor
positioning gains `container-type: anchored`, `@container anchored()`,
`@position-try` names across shadow trees, and position areas in orthogonal
writing modes and inside positioned containers. Selectors serialize and
validate as the specification requires, and `:link-to()` and `:state()` are
supported. `@keyframes` are ordered by cascade layer across all author
sheets, pseudo-elements can be animated and transitioned,
`overflow-clip-margin` applies on scroll containers and animates, and line
breaking is tailored for inseparable characters and iteration marks. On the
official CSS tests, measured against the 0.2.79 code on the same machine,
the named assertions passing rose from 94.83 % to 95.56 % and the CSS visual
reftests from 82.27 % to 83.44 %
([record](docs/benchmarks/wpt-css-2026-12-22-v0.2.80.md)).

Android: the allocator purge works on Android 9 and also runs when a tab is
hidden, which lowers memory use. A link opened in a new tab shows a toast,
and the system clipboard can be pasted into the URL bar.

Fixes: undo keeps typed text in one step, because the user validity markers
no longer split the editing history. A fixed-layout table with `calc-size()`
widths stays fixed while it is measured. A smooth scroll test no longer
depends on frame timing.

### Known limits

- `css-grid/stretch-grid-item-button-overflow.html` (reftest) fails: 0.2.79
  passed it by accident, because the empty button and the reference were
  both wrongly tall. A correct grid minimum contribution now shows that an
  empty button keeps one line of height.
- The JS-originated `currentColor` subtest of
  `css-properties-values-api/at-property-animation.html` fails only because
  the preceding, already failing, CSS-animation `currentColor` subtest leaks
  an inline colour; it passes when run alone.
- The limits listed for 0.2.79 that concern service workers, CSS 2 counters
  and the Galaxy S8 repaint still apply.

## 0.2.79

Frames: cross-origin iframes under translucent page layers (dimmers,
dialogs, blurred headers) are composed under those layers instead of
showing blank, including frames that are rotated, scaled or skewed and
remote frames inside a same-origin child. Pointer input follows the
visible frame in these cases, matching Chrome 159 in 31 of 32 checked
cases; a visible iframe with `pointer-events: none` still keeps its input
on purpose.

Scrolling on Android: pages with blurred sticky or fixed headers, in-flow
`backdrop-filter` boxes and 3D transforms keep the tile pipeline instead
of repainting the whole page, and animated content no longer widens the
repaint to the whole page.

CSS: more of sizing, backgrounds, flexbox (including automatic minimum
sizes with `aspect-ratio`) and container queries. On the official CSS
tests, measured against the 0.2.78 code on the same laptop, the named
assertions passing rose from 94.26 % to 94.82 % and the CSS visual
reftests from 82.20 % to 82.35 %
([record](docs/benchmarks/wpt-css-2026-12-21-v0.2.79.md)).

Windows: an access violation that crashed forced-JIT test runs on some
processes is fixed. The JIT's layout probe could take a padding byte of
its sample objects for the object kind tag, so the native array fast path
could treat a proxy as an array; the probe now uses real data only and
checks its result.

### Memory

Bundled fonts are shared from the binary instead of being copied for each
font context. Parsed style sheets are about a fifth smaller. Hidden
Android tabs release their tile pool and layer tiles. GPU-mode canvas
buffers are created only where something paints, and an animated picture
showing the same frame no longer forces raster work while a CSS animation
runs on the compositor.

### Other changes

- WebGL buffers may hold up to 512 MiB in total.
- `about:home` shows current measurements and a separate Speedometer 3.1
  table, laid out as cards on narrow screens.
- Android shows the brand colour, not white, before a tab's first frame.
- Content-Security-Policy violations of a refused module worker import
  are reported even when the worker fails to load; `Worker.length` and
  `SharedWorker.length` are 1; a streamed `204` or `205` response is stored
  in the HTTP cache.
- U+000B stays a visible control character instead of breaking the line.
- The WPT runner limits each test's address space with `setrlimit` instead
  of a shell.

### Known limits

- The serialization of an animated `calc-size()` minimum or maximum size
  still differs from the parsed form; CSSOM reports the used size.
- Counter scope still follows the newer CSS Lists rule, so four CSS 2
  counter tests fail.
- Some service worker variants of IndexedDB and fetch tests time out.
- On the Galaxy S8 a whole repaint of a tall page under a full-screen
  blurred overlay can take more than a second (also in 0.2.78).

## 0.2.78

Brand: the Möbius symbol and wordmark appear in the app, on `about:home`,
in the splash screens and in the Android launcher icon, whose symbol now
fills the adaptive icon's safe zone.

Frames and messaging: `postMessage` and message ports work across isolated
cross-site frames, including large messages.

CSS: registered custom properties animate, `box-decoration-break: clone`
is supported and SVG `textPath` follows more of the specification. On the
official CSS tests the named assertions passing rose from 89.59 % to
94.26 % ([record](docs/benchmarks/wpt-css-2026-12-20-v0.2.78.md)).

### Memory, scrolling and rendering

Large embedded dialogs on high-density screens can use a smaller backing
surface while retaining their CSS dimensions and device pixel ratio.
Clicks follow the visible frame through scrolling, transforms and zoom.
Adjacent large integer stacking levels remain distinct.

Hidden tabs report visibility changes and run timers and animations less
often. Deeply nested timers respect the 4 ms minimum delay.

Documents in the same process can share script source text. An inline
script stored in one text node can use the same immutable bytes as the
JavaScript engine. Editing that node gives the DOM its own copy. Functions
that have yet to run share empty bytecode tables and reuse their existing
names and parameter counts.

On Linux and Android the background allocator counts free space in
chunks and individual pages during the same walk of the free lists.

Each page can load up to six images concurrently in the background,
including requests queued by later style changes. Removing a background
releases the page's reference to its pixels. The browser can also discard
decoded pixels of a detached still image when it has a source to restore
them from. Reattaching the element or drawing it to a canvas makes the
pixels available again. Multiple densities of the same decoded image share
its pixels and keep their own natural dimensions. A video painted into a
page can use the decoder's current frame directly.

When memory runs low the browser releases old paint snapshots and
unreferenced image buffers. Images that have finished downloading stay
available while the page processes the load notification. See
[image memory](docs/image-memory.md).

On Android the GPU tile array starts at up to 24 MiB for a phone-sized
scene. Larger scenes can use the full budget (48 MiB by default). After
three seconds of presenting frames without tiles the presenter releases
all but one slice. Returning to tiles repopulates the cache. Static
embedded frames no longer require a fresh texture upload on every
redraw. The compositor checks which pixels are visible before copying
rows from a child frame. The browser can reuse the pixels in its existing
scratch canvas if the same child is still visible in the same position
with unchanged content. Video frames are always repainted.

The browser paints ahead in the direction of scrolling, adjusts the
distance to the scroll speed and uses nearby tiles as soon as they are
ready. Small edits can update part of a tile. Transform and opacity
animations can reuse the existing layout. Moving an anchor or one of its
ancestors still updates the boxes positioned relative to it.

A running transform can skip measurements of unrelated resize and
intersection targets. Moving a target or one of its ancestors still
updates the observation. Moving a node between documents refreshes the
tracking information. Scripts reading the size of an animated element
see the current frame's geometry.

### Video playback

MP4 files with B-frames could appear to move backwards every few frames.
The player now uses the presentation time of each picture while feeding
the decoder in the order required by the codec. A loop keeps the first
keyframe of the next pass. When seeking in a progressive MP4 or an
indexed WebM, the player can start decoding at an earlier keyframe
without showing the intervening pictures. Late audio from the old
position no longer moves the clock after a seek.

Direct MP4 playback also recognizes a clear AV1 video track when the
file reader leaves its codec unspecified. The player can present buffered
AV1 pictures while it decodes a slow packet. Silent videos keep their
starting position while loading. When paused, seeking can reach pictures
spaced further apart than the audio buffer covers.

### CSS and web APIs

The device pixel ratio now reaches media queries, image selection and
script in embedded frames. CSS changes cover zoom, text decoration,
overflow clipping, grid and flex layout, scroll and view timelines,
animation events and keyframes. Text with an explicit line height keeps
its baseline while scrolling at fractional display scales. View transition
names can use `ident()`. Empty stylesheet imports no longer request the
current document. Image selection handles nested color scheme choices.
Font fallback can select later named families. Inline SVGs support
font-relative sizes and respond to more style changes.

Classic and module service workers can intercept additional requests
from controlled pages and workers, including XMLHttpRequest. Registration
and cache data remain in memory. See the [service worker limits](docs/service-workers.md).
Performance observers gain paint, largest contentful paint, element and
long task entries. Resource Timing reports whether a stylesheet or script
blocked rendering when requested. A script that clears resource timings
also clears completed parser requests. Observers can clear or resize the
resource buffer from a buffer-full callback.

Frame removal and navigation deliver page lifecycle events. Pending
keepalive requests can outlive their document. The browser supports
`fetchLater()` and enforces quotas on deferred requests. Empty HTTP error
responses in frames retain their origin and framing restrictions.

The default TLS implementation uses rustls. The optional BoringSSL
backend requires the `tls-boring` feature. HTTP/2 request priorities and
client hints have also changed.

## 0.2.77

Touch input on Android. Pages now receive touch events (`touchstart`,
`touchmove`, `touchend`, `touchcancel`) and pointer events of type
`touch`, with implicit pointer capture, the compatibility mouse events and
`click` after a tap, and `dblclick` after a double tap. The page decides
who owns a gesture: when it cancels the touch or its `touch-action` rules
out the direction of the drag, the page keeps the finger and the browser
does not scroll; otherwise scrolling and flinging work as before. Touches
reach embedded frames from other sites. `touch-action` is parsed,
serialized and accepted by `CSS.supports()`.

Web API compatibility: Fetch Metadata headers, popups and their openers,
Content Security Policy (`script-src-attr`, `wasm-unsafe-eval`, inherited
policies for local schemes, `javascript:` URLs), IndexedDB, storage,
the scheduler, console, clipboard and notifications, `IntersectionObserver`
v2 and `ResizeObserver` fixes, and a new implementation of the WHATWG
Streams standard. Sandboxed frames without `allow-same-origin` now get their
own opaque origin: storage and cookies throw, messages carry a null origin,
requests send `Origin: null`, and the popup, modal and top-navigation sandbox
flags are enforced. IndexedDB stores `ArrayBuffer` values in a new format; a
profile opened again with an older version loses those values.

CSS: Media Queries 4 and 5 parsing and evaluation (ranges, calculations,
viewport units), container queries (name-only and axis selection, `cq`
units), `@import` with `layer()` and `supports()`, nested cascade layers and
`@scope` in shadow roots. CSS Fonts: validated `@font-face`,
`@font-feature-values` and `@font-palette-values`, a reworked `FontFace` and
`FontFaceSet`, per-platform generic families, and a font budget that fetches
only the weights a page uses. Anchor positioning gains `position-visibility`
and correct placement through transforms, scrolling and chains. Also the
`offset` shorthand, canonical transform serialization, `box-decoration-break:
clone`, the `white-space-collapse` keywords, `will-change` stacking contexts,
Typed OM colour values, and DOMMatrix, DOMPoint, DOMRect and DOMQuad
rewritten to the Geometry specification. The document's scrolling element now
follows the document mode, and `clientLeft`/`clientTop` report border widths.

GPU composition on Android (experimental, on by default). The page is
still painted by the CPU in tiles, and the tiles are composed on the GPU
with OpenGL ES; embedded frames and video are drawn over them as
CPU-composed patches. If the GPU fails, the browser falls back to the CPU by
itself. The "GPU compositing" switch in Settings turns it off; `RH_GPU` (on
Android the `debug.rabbithole.gpu` property) set to 0 or 1 overrides the
setting. On desktop the GPU presenter exists but stays off by default.

Web Platform Tests, subtests passed in 0.2.76 and 0.2.77 (same machine,
same WPT checkout, built-in test server, 2026-12-19):

| Area | 0.2.76 | 0.2.77 |
|---|---|---|
| css-transforms | 4778 | 5016 |
| css-conditional | 2260 | 2875 |
| css-fonts | 6906 | 8381 |
| css-anchor-position | 13050 | 13126 |
| cssom-view | 1646 | 1852 |
| css-typed-om | 11885 | 12131 |
| fetch/api | 3258 | 3278 |
| xhr | 1107 | 1125 |
| content-security-policy | 1899 | 1969 |
| IndexedDB | 2816 | 3115 |
| streams | 2049 | 2886 |
| intersection-observer | 238 | 376 |
| resize-observer | 92 | 118 |
| html/browsers/the-window-object | 255 | 632 |
| pointerevents | 693 | 886 |
| touch-events | 133 | 819 |

CSS reference tests: 17,453 to 17,468 of 19,627 pass, with no test that
passed before failing now.

The README has a rendering comparison with Chrome on four public pages.

## 0.2.76

Tiled rendering is on by default. Pages are painted in tiles, and after a
change only the damaged tiles are repainted and copied to the window, so
scrolling and small animations cost less. On desktop, fixed, sticky and
scrolling parts of a page are tiled as separate layers. The "Tiled
rendering" switch in Settings turns it off for tabs opened afterwards;
`RH_TILES=0` (on Android, the `debug.rabbithole.tiles` property set to 0)
turns it off regardless of the setting.

Fixes found while testing tiled rendering: clicks on fixed or sticky frames
from another site reach the frame again after the page has scrolled, and an
animated element over a fixed header no longer makes every frame copy the
whole canvas. One more CSS reference test passes (`ch` units in vertical
writing mode).

Correction to 0.2.75: its notes said that, in our tests, pages with many
embeds no longer had their renderer killed by Android. That was too
optimistic. On a phone with 4 GB of memory, a page with 12 embeds still has
its renderer killed when it reaches about 1.6 GB.

## 0.2.75

Decorative animations inside embedded frames you have not interacted with
(for example an animated background in an advertisement or widget from
another site) run at up to 30 frames per second, to save battery. Touching
or typing in the frame lifts the limit. Video, audio and animated pictures
are not limited, and neither is the page itself.

Embedded frames: a cross-origin frame far from the screen starts only when
the page scrolls near it. Frames that are far away, hidden or in a
background tab are throttled (no animations, animation frames or paints),
and a frame that is fully clipped no longer causes redraws. Each page keeps
a limited number of live frame documents (roughly 3 to 8, by device
memory); far frames you have not touched are unloaded and come back when
you scroll to them. In our tests, pages with many embeds no longer have
their renderer killed by Android. See
[Android frames](docs/android-frames.md) and
[multiprocess](docs/multiprocess.md).

Memory: function property storage is allocated at its exact size, big
heaps are compacted between tasks (equal strings shared, spare capacity
trimmed), `arguments` objects are sized once, lazily compiled functions no
longer keep their parse tree, and freed allocator pages are returned to the
operating system after frames or tabs go away (see
[script heap memory](docs/js-memory.md)). The collector can now also run
inside page event tasks, `MutationObserver` callbacks and `Reflect.get`.

Painting: images are downscaled faster, with a quicker mode while an
image's size is animating and an exact repaint once it settles (see
[image memory](docs/image-memory.md)). Partial repaints of rotated, skewed
or scaled content on high-density screens no longer leave stale pixels.

On a Samsung Galaxy A50 (2026-12-17), a page with an animated cross-site
embed on screen, total CPU of the app and its renderers after 40 s idle
(top-averaged samples, 2 rounds): about 330-335% with the 0.2.74 build and
about 165-192% with the frame changes of this release.

## 0.2.74

Settings has a "Performance overlay" switch (off by default). When it is
on, a small box over the page shows the memory and CPU of each process (the
browser and every renderer, named by site) and the frame rate. Memory is
each process's own pages (PSS, with swapped pages); graphics memory is not
included. The sampler runs only while the switch is on and the app is in
the foreground.

Video no longer starts by itself. A video starts when it is tapped, or when
the page starts it inside the tap, or when the site is allowed in the page
menu ("Video autoplay"). Pressing the page's own play button starts the
video without following a link that encloses it, and the press is
acknowledged at once. When the page hides the play button under another
element, the one that is visible at the tapped point is the one that
counts. Muted video that nobody can see (scrolled far away or in a
background tab) is paused underneath and resumes when it is near the screen
again; a paused video keeps one picture. Pages that expect the old
behaviour can be allowed one site at a time.

Touch scrolling coasts longer after a fling, and menus and sheets glide
instead of stopping at once.

Memory: the engine can leave images far from the screen undownloaded and
undecoded until scrolling approaches them, and release the decoded pixels of
large images that have gone far away (see
[image memory](docs/image-memory.md)). The browser app does not use this
yet: it loads far-away images with the page, because deferring them
repainted the whole page on scroll. The command line and the agent
do use it. Script heaps are collected more often and in smaller steps: the
collector now also runs while async functions, `Map` and `Set` callbacks,
`Array.from`, promise executors and `document.write` scripts are running,
a script heap shared by a page's frames is collected once, and workers are
collected between their tasks. Code that has not run for a while is
released and compiled again when called, and the object table grows by
half instead of doubling and gives back its empty tail when idle. System
fonts are mapped read-only instead of read into memory. Selectors and
declaration blocks are shared between the style rule index and the style
engine.

Animated pictures (GIF and similar) in the normal flow of a page keep
moving on a page that is not scrolled; before, they advanced only while
the page scrolled, and they stopped after scrolling them out of view and
back. Pictures in sticky headers and in transformed boxes keep animating
while the page is scrolled. Each new frame of an animated picture repaints
only the picture's own area, also inside filters, blending and 3D
transforms, instead of copying the page's list of drawing commands on
every frame.

Painting skips repeated frames and fixed layers when no pixel changed,
animation steps are slowed while repainting changes nothing and in
background tabs (events, promises and time values are kept), and changes
far apart on a page repaint as separate areas.

Diagnostics for developers are listed in
[diagnostics](docs/diagnostics.md); every one is off unless its
environment variable is set.

Consent dialogs and other pages that set the legacy `-webkit-box-orient`
or `-webkit-box-flex` properties on elements that are not a `-webkit-box`
no longer collapse into one letter per line; those properties now apply
only to a `-webkit-box`.

A stray closing brace in a style declaration no longer stalls page loading.

## 0.2.73

`postMessage` between cross-site frames that run in separate processes
now reaches any remote ancestor, and replies through `event.source` return
to the sender. The browser process, not the renderer, decides the origin
reported to the receiver and which frame handles each renderer may use,
checks that the sender's origin at posting time matches, and limits the
rate of messages per renderer. A page queues at most 512 outgoing remote
messages per task, within 4 MiB. Pending cross-frame mail, such as a
storage notice, no longer keeps idle nested frames re-rendering on every
tick.

Adding, removing or disabling style sheets updates the existing style rule
index instead of rebuilding the style engine, including rules inside
`@container`. A linked sheet re-enabled before it is read gets its rules
back. `document.styleSheets` is cached until the set of sheets changes, and
the CSSOM layer reuses parsed text and serialized rules. A changed
`@keyframes` rule, also inside an inactive `@media` or `@supports` group,
restyles the elements that use it.

Finished `fetch()` responses and body reads are delivered a time slice at a
time, each with its own microtask checkpoint, so due timers still run
during a burst of completions. `content: url()` images near the
viewport load even after the page-load image limit, and painted rows are
reused when images load before fixed layers are drawn.

## 0.2.72

Fixes in the JavaScript engine's property and call caches. A cached
prototype lookup is now discarded whenever the set of properties or the
storage of an object it depends on changes, including when a collection
compacts that storage. The counters that mark caches as out of date stop at
their maximum instead of starting again, and no cache is filled from then
on. This closes cases in which a cache could still be used after the data
it referred to had changed. Updating is recommended.

## 0.2.71

Android no longer discards background tabs when the app is hidden; only
memory pressure reported by the system does. Paused MSE video shows its
first picture and the picture at a paused seek target.

A script task that exceeds its time budget (now 30 s, previously 5 s) first
receives a catchable `Error("Script execution timed out")`, so `catch` and
`finally` run. A task that keeps running 5 s after that error is stopped as
before.

Dynamic scripts with `async = false` run in insertion order, and new
script elements report `async` as true. `fetch()` and `new Request()` read
a Request's internal state instead of properties defined on the instance.
`getElementsByClassName`, `getElementsByTagName(NS)` and `children` are live
collections. Window proxies passed between same-origin frames without a
shared realm keep their identity instead of failing to clone.
`unhandledrejection` and `rejectionhandled` events are dispatched. Script
`fetch`, XHR and EventSource requests wait up to 300 s between reads, so
long-poll connections are no longer cut after 15 s; navigations keep the
15 s limit.

CSS layout gains 166 WPT reftests on the 0.2.70 corpus run recorded in
[the CSS-070 record](docs/benchmarks/wpt-css-2026-12-14-css-070.md):
inline spacing and wrapping, `text-indent`, `text-overflow`, the `font`
shorthand with CSS-wide keywords, float clearance, replaced min/max sizes,
`fit-content()`, `stretch`, quirks-mode percentage heights, percentage
padding in margin collapsing, aspect-ratio items and form controls in flex
and grid, and `line-clamp`. Invalid font, list-style and line-height values
are dropped.

Agent screenshots fetch images, backgrounds and web fonts that were skipped
during load, and agent typing reaches the focused child frame.

## 0.2.70

The regular Android build now runs web content in Android
[isolated services](docs/android-frames.md) by default, for tabs and
cross-site HTTP(S) frames. The browser process assigns sites to services,
brokers network access, routes input and composes the visible frame
surfaces. Four services serve top documents and four serve embedded
sites. When they are exhausted a frame can stay blank; it never falls
back to running in its parent. When a pool is full, the browser frees the
least recently used background tab or its frames, keeping its URL and
scroll position for a reload on return. A frame that still cannot start
shows a tappable placeholder that distinguishes the process limit from a
load failure. Embedded sites get temporary storage
scoped to the top document. Turning off
[Site isolation](docs/android-frames.md#site-isolation-setting) in
Settings requires a native confirmation and runs web content in the
browser process.

Crash notices ignore isolated renderer exits and app reinstalls.

For isolated pages, H.264 is decoded with `AMediaCodec` in the browser
process. See [media codec support](docs/media.md).

Android scrolling keeps fixed headers, sticky layers and isolated
subframes in place while the page canvas moves. A present thread copies
frames into the window buffer. The frame layer budget is 8 MiB. Renderer
statistics report paint and timer callback time. See
[Android frames](docs/android-frames.md).

The desktop changes of 0.2.69 are unchanged.

## 0.2.69

The following isolation changes apply to the default desktop process mode.

The browser keeps a renderer tied to its assigned site. Cross-site
popups and redirects can switch processes before loading the destination.
At capacity, a navigation can be refused. A rejected form submission is
never replayed automatically.

Supported cross-site frames now run outside their owner's process. The
browser routes messages and input, checks embedding restrictions and
composes the visible surfaces, including video. Fixed and sticky frames
follow the owner's layers during scrolling. Embedded storage is
temporary and scoped to the top document and site. Some sign-in flows,
opaque sandboxed frames and large frame trees remain unsupported.
`ui-bench` can follow redirects and capture a composited viewport.

The browser checks opaque responses before delivery. A disposable
sandboxed process checks ambiguous classic scripts without executing
them. The browser also validates subsequent media byte ranges. See
[network broker limits](docs/multiprocess.md#network-broker-milestone-2).

Open a dedicated folder to allow local pages to use sibling resources.
Selecting one file limits access to that file. Windows also checks
directory handles and refuses junctions and offline files.

Private windows and UI test sessions create exclusive temporary profile
directories. Closing the last IndexedDB registry owner explicitly releases
the profile lock.

Web Crypto, blob URLs and WebSocket nonces and masks use operating system
randomness. If the source fails, `getRandomValues` leaves the destination
unchanged and reports an error.

The JITs share an executable memory budget. The x86-64 WebAssembly
compiler loads module literals from data memory. Windows checks page
permissions, limits DLL loading in child processes and prohibits dynamic
code in the script checker and interpreter-only renderers. The optional
AVC experiment remains excluded from the standard Windows build.

See the [process model](docs/multiprocess.md#process-model) for boundaries
and compatibility limits and [SECURITY.md](SECURITY.md) for reporting.

## 0.2.68

The Windows x64 MSVC GUI now runs web content in sandboxed renderer
processes by default. The browser verifies a restricted token, an empty
low-privilege AppContainer, a single-process job and Win32k lockdown.
A failed sandbox check stops the renderer. The browser limits crash
recovery attempts and can keep the window open when a renderer fails.
See the [Windows process model](docs/multiprocess.md#windows-experimental)
for the remaining isolation limits.

The browser coordinates IndexedDB transactions and retains Cache Storage
across renderer changes in a session. The segmented IndexedDB disk format
remains limited to isolated test profiles. Image downscaling reuses bounded
filter weights.

External JavaScript modules now run once per URL in a document, including
when a dependency imports the entry script again. The loader checks the
content security policy for each importer, including object URLs and
redirects during parallel module downloads. Scripts inserted with object
URLs also honor integrity metadata.

Sticky elements and their descendants now report their displaced positions
to scripts. Nested sticky boxes account for their parents' movement. The
renderer resolves CSS math expressions in sticky insets before sending
layers to the browser so headers stay in place between frames. Linux and
Windows reclaim a shared frame slot if the message cannot be queued.

The `ui-session` test driver can capture a page immediately after a wheel event
and again after the renderer responds. On Windows it reports browser
refusal log lines and rejected renderer messages separately.

Video playback now checks decoder startup before accepting a file's
metadata. A page can fall back to another source if the preferred video
cannot open. Video-only fragmented MP4 files with an empty duration header
use packet times to determine their end. Windows probes the system decoder
without requiring a delayed OLE32 import to succeed. The sandbox can still
prevent H.264 playback. The [software AVC experiment](docs/media.md#windows-avc-experiment)
requires a separate build and explicit run-time opt-in.

The [Windows measurements from 13 December 2026](docs/benchmarks/windows-2026-12-13.md)
cover the earlier candidate `4b9b453b`. Earlier compatibility and performance
results keep their original revisions.

## 0.2.67

On macOS, the renderer sends each frame from the IPC writer. When
three frame buffers are busy, a tab can request a fourth for a canvas
of up to 16 MiB within the existing process budget. The browser owns
the image storage and waits for a complete frame before displaying it.

On 12 December 2026, we compared `bec13e66` with 0.2.66 (`df2518e5`)
on a MacBook Air M5 running macOS 27.2.1 on AC power. The default UI
scored 0.32% lower on Speedometer 3.1 (`1386415be8fe`). The median
score ratio was 0.99675 across 20 alternating pairs of three iterations
at 1280 × 900, using ARM64 release builds with JIT enabled.

On the same Mac, `bec13e66` passed 2,049,798 of 2,167,450 WPT cases
(94.5719%). The 0.2.66 build passed 2,049,792 of 2,167,448 (94.5717%).
Each revision ran 38,242 pages of corpus `831baf28` with Cargo profile
`ci`, four workers and a 5 s base timeout. Five pages with fewer passes
on the candidate showed intermittent results on repeat runs.
[Measurements and conditions](docs/benchmarks/desktop-2026-12-12-v0.2.67.md)

The Linux and macOS GUI starts tabs in renderer processes by default.
Set `RH_MULTIPROCESS=0` to use threads. Windows and Android continue
to use threads. The startup log and `about:version` identify the selected
mode. Cross-site iframes share their parent renderer, and the renderer
limit can group different sites. Popups start in the opener’s process.
Site isolation is incomplete. The cross-site response filter implements
a CORB-like denylist and covers only part of ORB. [Process model](docs/multiprocess.md#process-model)

On 11 December 2026, integrated candidate `785110c1` scored 0.52% lower than the
0.2.65 baseline in 20 paired headless Speedometer 3.1 runs on a MacBook
Air M5. In 12 UI pairs on the same candidate, renderer processes scored
0.84% lower than threads. Across four startup pairs, processes added a
median 8.5 ms to first-frame time and 20.17 MiB to combined RSS with a
single local tab. [Measurement and conditions](docs/benchmarks/speedometer-2026-12-11-v0.2.67.md#integrated-candidate)

IndexedDB opens stores on demand and sends changed store data between
renderer and browser, with revision checks for concurrent writers. The
disk format stays RHIDB v1 and snapshots are replaced atomically.

Android's startup crash notice expires after 24 hours. Older reports
remain available in `about:crashes`.

## 0.2.66

Android scrolling reuses previously painted pixels, including on pages with
fixed and sticky content. Touches scroll the container under the finger and
preserve scroll locks. When Android discards a tab under memory pressure,
RabbitHole restores its saved scroll position as it reloads. Turning the
screen off keeps the active tab. The mobile tab list can close all other tabs.

Android now plays audio through AAudio. Videos in iframes use their own
compositing layers, and Android can enter video fullscreen and return to the
previous orientation. Buffered media responses deliver available chunks in
the same event-loop turn. The about:media page shows the audio backend,
decoder activity and video layer counters.

Ad and tracker blocking defaults to off. It can be enabled in
about:settings. An explicit setting saved in an existing profile is
preserved. Touch scrolling can find containers across shadow roots and
assigned slots. Android screen orientation and paint diagnostics use the
shared thread-local key pool.

Known limitations include long YouTube videos cutting out when YouTube
requires player attestation, some Shorts staying on the current video after
a swipe, slow rendering and occasional blank areas on Reddit feeds, and the
appearance of the pseudo-elements of checkboxes and radio inputs with
`appearance: none`.

Inserting a document stylesheet can limit restyling to elements that could
match the new selectors. On a 12,022-node synthetic feed in three paired
runs on the Dell WSL2 host,
inserting a sheet with no matches went from 129.6 to 11.7 ms. Editing an
existing sheet took 129.2 and 130.8 ms. [Measurement and conditions](docs/benchmarks/document-sheet-insertion-2026-12-11.md)

A three-pair Galaxy S8 test of a local feed measured faster slow scrolling
and more incomplete frames during fast forward scrolling.
[Android feed measurement](docs/benchmarks/android-feed-2026-12-11-v0.2.66.md)

Speedometer 3.1 on a MacBook Air M5 on 11 December measured candidate
`4e9a3f86` against `b926a44f` at a median pair ratio of 0.9940
(20 pairs, range 0.9883–1.0023). [Measurement and conditions](docs/benchmarks/speedometer-2026-12-11-v0.2.66.md)

The full macOS WPT testharness run on 11 December covered 38,242 pages per
revision. Candidate `4e9a3f86` passed 2,049,900 of 2,167,720 counted cases
and `b926a44f` passed 2,049,859 of 2,167,726. [WPT run and fullscreen follow-up](docs/benchmarks/wpt-2026-12-11-v0.2.66.md)

Directed Mac reruns found a service-worker performance-timing timeout
and an intermittent media track cloning failure. Four historical
fullscreen checks fail because the video element exposes WebKit aliases.

## 0.2.65

Version 0.2.65 adds an experimental multiprocess and sandbox mode on Linux and
macOS, off by default and enabled with `RH_MULTIPROCESS=1`. Tabs run in
renderer processes keyed by site (up to 12, `RH_RENDERER_LIMIT`); each
renderer enters an operating system sandbox (seccomp-bpf and Landlock on
Linux, Seatbelt on macOS) and reaches the network, cookies, storage, files,
video and audio only through the browser process under a strict per-site
policy. Cross-site iframes still run in their parent's renderer and get no
cookies or storage there, no CORB-like filtering is applied yet, WebRTC is
unavailable in that mode, and Windows and Android still run content in
threads. See [docs/multiprocess.md](docs/multiprocess.md).

The browser gains an EasyList-syntax ad and tracker blocker (EasyList and
EasyPrivacy bundled, a per-site switch and updatable lists), a reader view
(`about:reader`, F9) and an "Open in default browser" command. Every video is
composited as its own layer; H.264 is decoded by the system on Android and
macOS. The Android app gains a mobile layout, the system fonts, an
application icon, link forwarding, public downloads with share and open-with,
home screen shortcuts, background tab discarding and a smaller JavaScript
heap, a sliced teardown of the previous page, crash reports with the system
exit reasons, a fix for the thread-local key exhaustion that aborted some
phones, and touch scrolling that passes from iframes to the page. WebGL 1
exposes `WEBGL_draw_buffers`. The boolean media features `(hover)`,
`(any-hover)`, `(pointer)` and `(any-pointer)` now match their values, and
only image inputs map their `width` and `height` attributes.

Known regressions: `MediaSource.isTypeSupported` reports VP8, VP9 and AV1 as
unsupported where H.264 decodes natively (now including macOS), which fails
WebM-based media-source tests; and `getComputedStyle` of the `::before` of an
`appearance: none` checkbox or radio no longer matches its child box. On a
4 GB phone with more than a hundred tabs, a heavy page can stay blank for
minutes while the app is short of memory.

Speedometer 3.1 on a MacBook Air M5 on 10 December measured the candidate
`29313cfb` against 0.2.64 at a median pair ratio of 1.0282 (20 of 20 pairs
faster). The full WPT testharness run of both versions on the same Mac passed
2,049,734 and 2,049,740 subtests of about 2,167,000; the losses are
explained, and two of them are fixed in the release.
[Speedometer](docs/benchmarks/speedometer-2026-12-10-v0.2.65.md) · [WPT](docs/benchmarks/wpt-2026-12-10-v0.2.65.md)

## Notes current at 0.2.64

RabbitHole is young but already runs real, heavy sites: Google search,
YouTube (playback with sound and AV1/VP9 video), Wikipedia,
Reddit (infinite scroll), BBC, Hacker News, the Svelte playground (WebAssembly
bundler in a Worker) and Speedometer 3.1 end to end. Everything below is our own
code unless noted in [Dependencies](README.md#dependencies).

The JavaScript JIT is **on by default** in desktop builds with a supported
native backend. Version 0.2.56 adds the AArch64 baseline compiler, including
Apple silicon. `--jit=off` or `RABBITHOLE_JIT=off` selects the interpreter.
In a paired Speedometer 3.1 run on x86-64 on 17 November 2026, the JIT was
faster in 10 of 10 blocks, with a median of 1.020×.
[Measurement](docs/benchmarks/speedometer-2026-11-17-jit-default.md) · [JIT design](docs/jit-design.md)

The full WPT testharness run of the 0.2.64 candidate on 6 December passed
2,049,634 of 2,167,309 subtests across 38,242 pages (2,049,437 of 2,167,236
for 0.2.63 earlier the same day). It also lists the pages that lost
subtests and the network areas measured with wptserve. The 29 November
snapshot `51dc6a1c` passed 17,066 of 19,627 CSS reftests.
[WPT 0.2.64](docs/benchmarks/wpt-2026-12-06-v0.2.64.md) · [CSS reftests](docs/benchmarks/wpt-css-2026-11-29-v0.2.56.md) · [WPT 0.2.63](docs/benchmarks/wpt-2026-12-06-v0.2.63.md)

## 0.2.59

Version 0.2.59 validates and simplifies CSS math functions, adds `calc-size()`,
`calc-mix()` and inline `if()`, implements the CSS Typed OM and registered
custom properties, and computes flow-relative (logical) properties. Module
imports honour Content Security Policy nonces and referrer policies, and JSON,
CSS and text modules use their own request destinations. Canvas gains color
spaces, image shadows, text ink extents and origin-clean tracking; forms,
labels, `<track>` text tracks, `srcset` and script error reporting follow the
specification more closely. `focus()` checks only the element's own rendering,
autofocus is left to the top-level document, and removed frames count towards
the collector's memory budget.
WPT's network areas are now also measured with the checkout's own wptserve:
`referrer-policy` 8,391 / 8,815, `fetch` 6,375 / 8,595 and
`content-security-policy` 2,293 / 4,331; `css/css-values` passes 9,022 of
10,366 and CSS reftests 17,193 of 19,627. These are targeted checks, not a new
full WPT run.
[Compatibility checks](docs/benchmarks/compatibility-2026-12-02-v0.2.59.md) · [wptserve record](docs/benchmarks/wpt-wptserve-2026-12-02.md)

On 2 December, full Speedometer 3.1 on the MacBook Air M5 measured 0.2.59
against 0.2.58 at a median pair ratio of 0.9990× (5 of 10 pairs faster).
[Measurement](docs/benchmarks/speedometer-2026-12-02-v0.2.59.md)

## 0.2.58

Version 0.2.58 runs same-origin frames in one shared scripting agent, so their
windows, documents and nodes are directly accessible to each other. Custom
element reactions, Shadow DOM, editing, `Range` and selection keep their
identity across those frames and through node adoption. Lazy images in frames
that are not rendered wait until they are, and eager images finish loading
before the window's `load` event. A closed frame's JavaScript memory and
native code are released with it.
[Targeted compatibility checks](docs/benchmarks/compatibility-2026-12-01-v0.2.58.md)

On 1 December, full Speedometer 3.1 measured the 0.2.58 engine against 0.2.57
in median: 1.31% lower score on native Windows (9 of 10 pairs slower), 0.35%
and 1.26% below in two Dell WSL2 runs, and 0.88% and 1.74% below in two
MacBook Air M5 runs. [Measurements](docs/benchmarks/speedometer-2026-12-01-v0.2.58.md)

## 0.2.57

Version 0.2.57 displays images that finish loading in idle same-origin frames
and delivers their `load` and `error` events in the frame. Native text fields
and editable content share undo and redo between keyboard shortcuts and
editing commands, including focus and selection restoration. The cascade
evaluates parameterless CSS custom functions with tree-scoped names and
container conditions, including on elements styled through `::part()`.
Android arm64 builds use the baseline JavaScript JIT by default.
Repeated DOM queries reuse previously parsed selectors and match the current
document on every call.
[Targeted compatibility checks](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md)

On 30 November, repeated selector queries dropped from 13.68 to 2.68 ms in a
paired Dell fixture. Full Speedometer 3.1 measured 0.99813× versus 0.2.56
and 0.99419× versus 0.2.55. The 0.2.56 difference fell within the observed
same-binary variation. [Dell measurements](docs/benchmarks/speedometer-2026-11-30-v0.2.57.md)

## 0.2.56

Version 0.2.56 adds scrolling with the arrow keys, Space, Page Up, Page Down,
Home and End. It corrects grid, flex and vertical layout, inline fixed
backgrounds during scrolling, and image rendering through `content: url()`.
Stylesheets and fonts requested during page load are available to load-time
scripts. Requests after the load event can finish in the background. It also
improves custom-element lifecycle callbacks across documents and applies
Trusted Types checks to changes in SVG script text.

The 29 November full Speedometer 3.1 run on the Dell measured `792259a7`
at 1.00180× versus the earlier 0.2.56 candidate and 0.99689× versus
published 0.2.55. The same revision with native JIT on the MacBook Air M5
measured 0.99968× versus the earlier native JIT candidate and 1.07159×
versus the published 0.2.55 interpreter. [Speedometer measurements](docs/benchmarks/speedometer-2026-11-29-v0.2.56.md)

## 0.2.55

Version 0.2.55 makes layout independent of its history: incremental results
match a full recomputation on 12 public sites while hovering and scrolling
(before, a video site and a code hosting site diverged), restyles after
`:has()` changes stay local (816 to 352 elements per pass on a video site),
scroll anchoring keeps visible content in place while content above it
loads, consent dialogs with backdrop filters no longer move while scrolling,
and the script time limit is also checked in loops of native callbacks.
The Dell integration snapshot measured 0.997× versus 0.2.54. The published
revisions measured 0.9968× in the controlled interpreter comparison on the
MacBook Air M5. [Dell record](docs/benchmarks/stability-2026-11-29-v0.2.55.md) · [Published 0.2.55 release and Mac result](https://github.com/i234dev/RabbitHoleBrowser/releases/tag/v0.2.55)

## 0.2.54

Version 0.2.54 passes 16,844 of 19,627 CSS reftests (85.8 %, from 16,578):
inline elements with opacity, inline margins, root backgrounds, outlines,
replaced elements with aspect ratios, tables, list markers, containment and
CSS parsing. Incremental restyles resolve `rem` against the root's font size
(titles on a video site no longer alternate between two sizes). Speedometer
3.1 1.009× ([record](docs/benchmarks/css-2026-11-28-v0.2.54.md)).

## 0.2.53

Version 0.2.53 extends those layers to sticky headers, to several fixed
groups with content painted between or above them, and keeps them while an
element has focus (the focus ring is a layer of its own): on a real news
site the header no longer moves at all while scrolling, where 0.2.52 still
fell back after its consent dialog. Speedometer 3.1 1.003×
([record](docs/benchmarks/page-layers-2026-11-28-v0.2.53.md)).

## 0.2.52

Version 0.2.52 keeps `position: fixed` headers and bars in place while the
interface scrolls ahead of the page's repaint: they are composited as a
separate layer (on Windows, both bars of a test page identical in 45 of 45
captures during wheel scrolling, from 2 of 45). Speedometer 3.1 1.002×
([record](docs/benchmarks/fixed-layer-2026-11-28-v0.2.52.md)).

## 0.2.51

Version 0.2.51 rejects most selectors during style recalculation with a
per-element filter of class names (about 8 % less CPU on a news front page),
skips the search for inline containing blocks when no positioned element
needs one, and composites video with fractional bounds on the content raster
grid instead of repainting the page (22 fps between 10 and 40 s of a public
video page on Windows). Speedometer 3.1 1.001×, WPT unchanged
([record](docs/benchmarks/performance-2026-11-27-v0.2.51.md)).

## 0.2.50

Version 0.2.50 presents video frames independently of the page's script
thread (a public video page on Windows went from 5–10 to 20–22 fps), plays
Opus audio in real time, and builds font glyph geometry only for glyphs that
are drawn: 190 MiB less on the video page, and a text-heavy page renders 5.9×
faster. Editing passes 98.6 % of WPT (from 96.5 %), IndexedDB, WebGL, Web
Audio and WebRTC load on first use, and mutation observers are notified in
the specified microtask order. WPT testharness: 91.7 % of 2,118,802 subtests
([record](docs/benchmarks/wpt-2026-11-27-v0.2.50.md)); Speedometer 3.1 1.009×.

## 0.2.49

Version 0.2.49 makes small DOM changes on large pages up to two orders of
magnitude cheaper: a class change on a developer reference page went from
31 ms to 0.08 ms, appending text on a repository page from 31 ms to 2.5 ms
([record](docs/benchmarks/interaction-2026-11-27-v0.2.49.md)). `:has()`,
attribute selectors, container queries and attributes without visible effect
no longer restyle or relayout the whole document. On Windows, video sites get
H.264 decoded through Media Foundation (the decoder could not be opened in
earlier versions), video conversion uses SSE2, and video frames update only
their own pixels instead of the page layout. Speedometer 3.1 is unchanged
(1.0006×); web platform results are unchanged or better.

## 0.2.48

Version 0.2.48 is **1.032× faster than 0.2.47 on Speedometer 3.1** (7 of 8
paired runs; jQuery 1.13×, React-Redux 1.12×, SVG charts 1.11×,
[record](docs/benchmarks/speedometer-2026-11-26-v0.2.48.md)). Compiled
JavaScript functions now call each other and return in native code, common
builtins such as `hasOwnProperty`, `Array.isArray` and `Math.round` are
computed inline, and the shared property cache also serves stores, missing
properties, `typeof`, for-in and object creation. The JIT may keep up to
48 MiB of code per thread (previously 16 MiB). Web platform and CSS results
are unchanged.

## 0.2.47

Version 0.2.47 is **1.162× faster than 0.2.46 on Speedometer 3.1** (8 of 8
paired runs; chart and SVG suites 1.3–1.5×,
[record](docs/benchmarks/speedometer-2026-11-25-v0.2.47.md)). Child frames,
inline SVG and canvas 2D are rasterized when the page is presented, not inside
script work, and canvas 2D records its drawing until pixels are needed. Network
work leaves the main thread: `navigator.sendBeacon` sends in the background
with its body, module graphs download in parallel, and the Cache API stores
bodies as bytes indexed by URL. Text shaping reuses faces and plans, compiled
page scripts are shared between frames, and ordered lists renumber only after
a changed item. Loading a large repository page drops from 2.3 s to 0.96 s and
a long encyclopedia article from 1.6 s to 0.99 s. Web platform and CSS results
are unchanged from 0.2.46.

## 0.2.46

Version 0.2.46 completes several areas of the web platform. WPT testharness
rises to **89.8 %** (1,578,581 / 1,757,120 subtests on 38,226 pages;
[record](docs/benchmarks/wpt-apis-2026-11-25-v0.2.46.md)): HTML DOM 99.0 %,
CSS Color 99.1 %, CSS Grid 95.7 %, WebCrypto 99.9 % and editing 96.5 %. It adds
multi-column layout (`column-count`, `column-width`, spanners, balancing and
fragmentation), baseline alignment and subgrid in grid layout, CSS Color 4/5 at
full precision (`color-mix()`, relative colors, `light-dark()`), IANA time
zones on every platform (an embedded tz database when the system has none),
post-quantum and modern WebCrypto algorithms (ML-KEM, ML-DSA, Ed448, X448,
AES-OCB, SHA-3, Argon2), the editing algorithms of the WPT reference
implementation, and fixes for CSS transitions that never started after a style
sheet change. WPT CSS reftests reach 84.5 %
([record](docs/benchmarks/wpt-css-2026-11-25-v0.2.46.md)). Speedometer 3.1 is
1.027× faster than 0.2.45 in 8 of 8 paired runs; chart drawing with canvas 2D
is 1.45× faster ([record](docs/benchmarks/speedometer-2026-11-25-v0.2.46.md)).

## 0.2.45

Version 0.2.45 opens the 0.2 series with a broad pass over the web platform
APIs, measured with WPT testharness: **87.4 %** of 1,756,838 subtests on 38,226
browser pages, against 44.0 % for 0.1.44 on the same pages
([record](docs/benchmarks/wpt-apis-2026-11-24-v0.2.45.md)). It adds rich text
editing (`execCommand`, `beforeinput` target ranges and keyboard editing in
`contenteditable`), WebCrypto with native primitives (SHA, HKDF/PBKDF2, AES-GCM,
ChaCha20-Poly1305, ECDH/ECDSA on NIST curves, X25519, Ed25519 and RSA), WebRTC
data channels over UDP with ICE, DTLS and SCTP, CSS anchor positioning with
`position-try` fallbacks, motion paths, wide-gamut computed colors, popovers,
declarative shadow DOM options, Blob/File/FormData/XMLHttpRequest conformance,
structured cloning across frames and workers, and restricted network ports.
WPT CSS reftests rise to 83.7 % with no test lost
([record](docs/benchmarks/wpt-css-2026-11-23-v0.2.45.md)). Speedometer 3.1 is
about 0.7 % slower than 0.1.44 in 22 paired runs; no single cause was found
([record](docs/benchmarks/speedometer-2026-11-23-v0.2.45.md)). The cryptography
and WebRTC dependencies add about 7 MB to the executable (Linux 37.1 → 44.6 MB,
Windows 37.4 → 43.8 MB). From this version the
last version number counts deliveries without resetting (0.1.44 → 0.2.45).

## 0.1.44

Version 0.1.44 fixes app startup on popular sites: built-in Web APIs
(`MessageChannel`, `requestIdleCallback`, `scheduler.postTask`, observers) keep the
engine's own timers when pages replace `setTimeout`; stylesheet `<link>` load
events fire after a script forces layout; frames inside shadow trees keep their
document; `:scope` matches the element a DOM query runs on; parser-inserted
external scripts fire `load`/`error`. Speedometer 3.1 is about 0.7 % slower than
0.1.43 ([record](docs/benchmarks/speedometer-2026-11-21-v0.1.44.md)).

## 0.1.43

Version 0.1.43 keeps single-page apps in their document: `location.href`,
`assign`, `replace`, `location =`, script link clicks and `window.open(…, '_self')`
that change only the fragment no longer reload the page (webmail reloaded after
opening each message), `pushState`/`replaceState` update the address bar and
back/forward history, and back/forward between entries of one document fire
`popstate`/`hashchange` instead of reloading. Content decoding accepts every
`Content-Encoding` line and the lenient brotli/gzip/zstd cases browsers accept;
undecodable video-only files fall back to the next `<source>`; built-in Web API
functions print as native code; `atob` follows the forgiving-base64 rules; module
import maps are parsed once ([measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.43.md),
[Speedometer](docs/benchmarks/speedometer-2026-11-21-v0.1.43.md)).

## 0.1.42

Version 0.1.42 fixes problems found on popular websites: `parentElement` no
longer returns a shadow root, `iframe.sandbox` and `link.sizes` are token lists,
`navigator` members live on `Navigator.prototype`, network-information and
media-device objects are event targets, CSS `env()` and
`getComputedStyle().getPropertyValue('--x')` work, anchor URL parts can be
set, `background-clip: text` applies to inline elements, a no-cors fetch drops
unsafe headers instead of failing, and `WEBGL_debug_renderer_info` exists.
The baseline JIT handles more property caches natively; Speedometer 3.1 is
1.033× faster than 0.1.41 ([record](docs/benchmarks/speedometer-2026-11-21-v0.1.42.md)).

## 0.1.41

Version 0.1.41 is 1.069× faster than 0.1.40 on Speedometer 3.1 (8 of 8 paired
runs, every suite faster; NewsSite 1.16–1.23×, [record](docs/benchmarks/speedometer-2026-11-21-v0.1.41.md)):
function `prototype` objects are created on first use, call scopes take one
allocation, and frames copy precompiled built-in scripts instead of compiling
them again. Glyph outlines are fitted to the pixel grid vertically, as FreeType
light hinting does (WPT CSS 83.5 %, [measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.41.md)).

## 0.1.40

Version 0.1.40 is 1.119× faster than 0.1.39 on Speedometer 3.1 (8 of 8
paired runs, every suite faster; [record](docs/benchmarks/speedometer-2026-11-21-v0.1.40.md)):
the JavaScript allocator and collector are cheaper (collector time over three
iterations 5.2 s → 1.8 s), custom-property maps are layered instead of copied,
and `querySelector` uses attribute and class indexes; pages with many DOM
nodes load up to 1.4–1.5× faster. `line-height: normal` follows the first
available font's metrics, with `ascent-override`, `descent-override` and
`line-gap-override` (WPT CSS 83.0 %, [measurement](docs/benchmarks/wpt-css-2026-11-21-v0.1.40.md)).

## 0.1.39

Version 0.1.39 fixes web compatibility: `DOMTokenList` (`classList`) answers
indexed reads (`classList[0]`), which webmail with inbox category tabs needs
to start; web fonts register every `unicode-range` subset of a face and
variable fonts are drawn at their declared weights; consecutive floats add
up in max-content widths; service workers and pages exchange messages
(`postMessage`, `clients.matchAll`, `MessageChannel`). Speedometer 3.1 is
unchanged against 0.1.38 ([record](docs/benchmarks/speedometer-2026-11-20-v0.1.39.md)).

## 0.1.38

Version 0.1.38 is 1.133× faster than 0.1.37 on Speedometer 3.1 (8 of 8 paired
runs; NewsSite 1.8–1.9×, TodoMVC ES6 Complex-DOM 1.48×,
[record](docs/benchmarks/speedometer-2026-11-20-v0.1.38.md)). Text selection is
real: mouse drag, double and triple click, Shift+click, Ctrl+A/Ctrl+C, the
Selection API, `::selection` and the CSS Custom Highlight API (WPT `/selection/`
98.3 % of subtests). SVG filter primitives work through `filter: url()`
(filter-effects 75.9 %). WPT CSS reftests: 82.7 % (16,228 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-20-v0.1.38.md)).

## 0.1.37

Version 0.1.37 raises the WPT CSS reftests to 82.1 % (16,122 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-19-v0.1.37.md)):
- vertical writing modes (writing-modes 45 % → 79.5 %);
- 3D transforms with `perspective`, `preserve-3d`, `backface-visibility` and
  the individual `translate`/`rotate`/`scale` properties (transforms 47 % → 92.6 %);
- container queries and container units, wide-gamut colour interpolation,
  `revert-layer`, typed `attr()`, CSS math functions, `:dir()`/`:lang()`.

Cookies follow RFC 6265bis more closely: quoted values are kept, SameSite is
persisted, windows merge rather than overwrite the cookie file, and documents
honour their referrer policy (single sign-on flows). Speedometer 3.1 is
unchanged against 0.1.36 (0.9993×, [record](docs/benchmarks/speedometer-2026-11-20-v0.1.37.md)).

## 0.1.36

Version 0.1.36 raises the WPT CSS reftests to 76.4 % (14,996 / 19,627,
[measurement](docs/benchmarks/wpt-css-2026-11-19-v0.1.36.md); from this run on,
a reftest with several match references passes when any of them matches, as
WPT specifies):
- UAX #14 line breaking, justification, hyphenation and skip-ink
  underlines (css-text 76.2 %);
- `::first-letter`, floats, tables and sticky positioning (CSS2 91.0 %);
- border-image, conic and tiled gradients, gradient colour spaces, SVG images
  at their drawn size, EXIF orientation, line-clamp and OpenType font
  features (backgrounds 81.6 %, images 86.1 %).

An iframe whose document changes only its URL fragment is no longer reloaded,
and images served from the cache fire `load`. Speedometer 3.1 is 1.0095×
faster than 0.1.35, in 8 of 8 paired runs
([record](docs/benchmarks/speedometer-2026-11-19-v0.1.36.md)).

## 0.1.35

Version 0.1.35 raises the WPT CSS reftests from 63.2 % to 67.9 % (13,328 /
19,627, [measurement](docs/benchmarks/wpt-css-2026-11-19.md)):
- `clip-path` basic shapes, SVG `url()` clip paths, `border-shape` and `corner-shape`
  (css-masking 25.0 % → 67.7 %);
- grid track sizing, alignment and subgrid fixes (grid 58.7 % → 76.9 %);
- flexbox and intrinsic sizing (flexbox 69.3 % → 84.3 %, sizing 50.7 % → 69.2 %);
- `font-stretch` matching.

CSS animations present at load now run, and the Web Animations API is
implemented (`element.animate()`, `getAnimations()`, `CSSAnimation`/`CSSTransition`
objects; WPT web-animations subtests 31.5 % → 49.1 %, partial measurement in the
same record). DOM fixes make the Cloudflare dashboard's sign-in render. Speedometer
3.1 is 1.016× faster than 0.1.34 in paired runs, but the NewsSite tests are 2 to
2.5 % slower ([record](docs/benchmarks/speedometer-2026-11-19-v0.1.35.md)).

## 0.1.34

Version 0.1.34 completes JavaScript up to ES2025: test262 passes 99.93 % of the
executed files outside Intl and 99.90 % overall (ECMA-402 98.6 %), `SharedArrayBuffer` memory is
shared between threads with real `Atomics`, module cycles with top-level `await`
follow the specification, and Intl gains `DurationFormat` and specification-level
`NumberFormat`, `PluralRules`, `DateTimeFormat`, `Locale`, `ListFormat`,
`RelativeTimeFormat`, `DisplayNames`, `Segmenter` and `Collator` ([measurement](docs/benchmarks/test262-2026-11-18-v0.1.34.md)).
Speedometer 3.1 and page loads are unchanged by these changes (paired runs:
1.002× and 1.001×).

## 0.1.33

Version 0.1.33 reuses an element's custom property map when neither its parent's
map nor its own declarations changed: pages with many custom properties load up
to 1.34× faster, other pages and Speedometer 3.1 are unchanged
([measurement](docs/benchmarks/page-load-2026-11-18-vars-reuse.md)).

## 0.1.32

Version 0.1.32 loads pages with large design-system stylesheets faster (18 %
over the benchmark pages) by sharing inherited CSS custom properties; Speedometer
3.1 is 0.8 % slower ([measurement](docs/benchmarks/page-load-2026-11-18-css-vars.md)).

## 0.1.31

Version 0.1.31 loads pages about 35 % faster: bundled fonts are parsed on
first use instead of at start-up, and font fallback checks a candidate's
character map before loading it ([measurement](docs/benchmarks/page-load-2026-11-18-fonts.md)).

## 0.1.23–0.1.30

Versions 0.1.23–0.1.30 made Speedometer 3.1 much faster, each step measured
on the complete suite with paired, rotated runs of identically built binaries
(the records give every pair, the per-suite results and the conditions):

| Version | Change | Speedometer 3.1 (median paired ratio) |
|---|---|---:|
| 0.1.30 | Frames repainted by damage instead of whole ([record](docs/benchmarks/speedometer-2026-11-18-frame-damage.md)) | 1.023× |
| 0.1.28 | Blurred box shadows cached instead of recomputed on every repaint ([record](docs/benchmarks/speedometer-2026-11-18-shadow-cache.md)) | 1.218× (TodoMVC 1.08–1.86×) |
| 0.1.27 | Frames and canvases at their own size copied directly when composited ([record](docs/benchmarks/speedometer-2026-11-18-image-copy.md)) | 1.020× |
| 0.1.26 | Layout fingerprints memoized per box ([record](docs/benchmarks/speedometer-2026-11-18-fingerprint-memo.md)) | 1.028× |
| 0.1.25 | Fast hashing of layout fingerprints ([record](docs/benchmarks/speedometer-2026-11-18-fingerprint-hash.md)) | 1.039× |
| 0.1.24 | Measured grid items reuse their published layout ([record](docs/benchmarks/speedometer-2026-11-18-grid-measure-cache.md)) | 1.068× |
| 0.1.23 | Flex items measured and stretched served by the layout cache ([record](docs/benchmarks/speedometer-2026-11-18-layout-cache.md)) | 1.056× (NewsSite 1.7×) |

## 0.1.22

Version 0.1.22 lowers the agent interface's token cost found by the
RH-AGENT-002 battery: `find` shows the card or table row around a short match
and its link, `snapshot` cuts page chrome before main-content lists, prints a
repeated URL once and table rows as single lines, and expand refs return only
the omitted items. Tool definitions and instructions are 11 % shorter.
Scripted scrolling (`scrollTo`, `scrollBy`, `scrollTop`) now fires `scroll`
events, so pages that load more content on scroll work when scrolled by script.

## 0.1.20

Version 0.1.20 adds mouse interaction with the page scrollbar and **Copy all**
in DevTools Elements, exporting the current main document as HTML. It also
preserves incremental paint damage when iframe images change at the same size,
queues script-requested scroll events to avoid recursive dispatch, and stops
resource `load` events at Document so they cannot multiply Window load callbacks.
Open desktop reports include a blank view after Gmail sign-in and GitHub pages
becoming unresponsive; these flows still need verification.

## 0.1.19

Version 0.1.19 fixes React-compatible assignments to replaceable Window
attributes, keeps fragment navigation within the same document in the MCP,
and adds real double-click interaction with `click double=true`. Hidden-control
errors also suggest hovering the container. The ten-step TodoMVC flow was
verified directly through MCP, including editing and persistence after reload;
this is a functional check, not a new model benchmark.

## 0.1.18

Version 0.1.18 included named Grid line placement, used Grid track values in
CSSOM, and bounded legacy frameset geometry. Directed visual checks passed
33/33 on that tested CSS revision; this is not a new full WPT coverage result.

## Conformance and benchmarks table at 0.2.64

The complete table from the 0.2.64 README. The README now shows a shorter
selection; the figures and their conditions are unchanged.

| Suite | Result | Notes |
|---|---|---|
| **test262** (ECMAScript) | **99.99 %** (46,060 / 46,064 run) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, corpus `2e58f87`, profile ci, 8 workers, interpreter and forced JIT. The 1,200 eligible Intl cases passed. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| **WPT testharness** (web APIs) | **94.6 %** (2,049,634 / 2,167,309 subtests, 38,242 pages) | Full run on 2026-12-06, 0.2.64 candidate `16687e91`, WPT `831baf28`, profile ci, native browser manifest excluding wptserve variants; pages that lost subtests since 0.2.63 are listed. [Measurement](docs/benchmarks/wpt-2026-12-06-v0.2.64.md) |
| **WPT CSS reftests** (pixel comparison) | **87.0 %** (17,066 / 19,627) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, WPT `831baf28`, 8 workers with automatic mouse actions. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| **WebAssembly spec testsuite** | **100 %** (66,757 / 66,757) | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, corpus `92a3d806`, profile ci, `spec_full`. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| html5lib tree construction | 1,945 / 1,945 | 2026-11-30, 0.2.57 candidate `5ab2d9b4`, WPT `831baf28`, 1,939 parser cases and 6 with script execution. [Measurement](docs/benchmarks/compatibility-2026-11-29-v0.2.57.md#integrated-conformance-on-30-november) |
| WHATWG URL tests | 899 / 899 (+ 278 / 278 setters) | 2026-11-29, 0.2.56 candidate `51dc6a1c`, WPT `831baf28`, profile ci. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Acid2 | **0 pixels** different from the reference | 2026-11-29, 0.2.56 candidate `51dc6a1c`, committed fixtures, both JIT modes, profile ci. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Acid3 | 100 / 100 | 2026-11-29, 0.2.56 candidate `51dc6a1c`, WPT `831baf28`, numbered testharness cases. [Measurement](docs/benchmarks/conformance-2026-11-29-v0.2.56.md) |
| Framework suite (React 18/19, Vue 3, Svelte 5, Lit 3, Preact, Solid, Alpine, htmx, jQuery) | 66 / 66 in both modes | functional DOM/input checks on 2026-11-14 (Europe/Madrid), v0.1.11 source `b88c8ff`, WSL2/Linux x86-64; JIT off/on with threshold 0 and incremental-GC stress, profile ci; [measurement](docs/benchmarks/frameworks-2026-11-14-v0.1.11.json), not a timing benchmark |
| Speedometer 3.1 on the Dell | **0.99650×** and **0.98738×** vs 0.2.57 (3 and 0 of 8 rounds) | 2026-12-01, engine `e3eb5a79`, corpus `1386415be8fe`, 20 workloads × 3 iterations, aligned headless release, native JIT and i7-12700H/WSL2 x86-64/CPU 8; native Windows MSVC: 1.31% lower median score. [Measurement](docs/benchmarks/speedometer-2026-12-01-v0.2.58.md) |
| JavaScript microbenchmarks | 27 cases, 432 observations | 2026-11-15, same v0.1.18 source and release/CPU conditions; individual medians/ranges, no aggregate speedup. `array_map` is **0.990×**. [All cases](docs/benchmarks/performance-2026-11-15-v0.1.18.md#individual-javascript-microbenchmarks) |
| Directed CSS pixel controls | 33 / 33 | 2026-11-15, bootstrap source `37cb93d`, profile ci; CSS code identical to final 0.1.18. 31 WPT cases and 2 local controls; no fresh global CSS/WPT percentage. [Scope](docs/benchmarks/performance-2026-11-15-v0.1.18.md#directed-css-controls) |

The built-in start page shows the complete compiled version and the latest
dated results from the committed records. Baseline-derived counts refresh at
build time; performance results retain their measurement context.
See [measurement sources and updates](tools/metrics/README.md).

[MCP benchmark: RabbitHole vs Chrome + Playwright](docs/benchmarks/mcp-2026-11-15-v0.1.15.md)
reports agent-task results supplied by the project owner for v0.1.15 on
15 November 2026, with three runs per task and browser.
