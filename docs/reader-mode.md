# Reader mode

Reader view shows the main article of a page without navigation, sidebars,
comments or advertising, in a plain, readable layout.

* Menu: main menu and page context menu, "Reader view" (F9). It is disabled
  on internal pages. Command line: `rabbithole reader <URL> [--dark] [-o FILE]`
  writes the generated HTML.
* The view opens in the same tab as `about:reader?url=<original>`; Back returns
  to the article. "View original" links to the original address.
* Reloading the reader page re-renders from the extraction kept by the tab's
  content thread (one entry, keyed by the original URL). If that entry does not
  exist (for example after restoring a session) the tab loads the original page
  instead; the reader view can be opened again from there.

## Extraction (`crates/engine/src/reader.rs`)

The extractor works on the DOM only and follows the readability approach:

1. Subtrees are dropped: script, style, nav, aside, footer, header, form,
   iframe, buttons and inputs, hidden elements (`hidden`, `aria-hidden`,
   inline `display:none`), landmark roles (navigation, banner, complementary,
   contentinfo, search, dialog), and elements whose class or id tokens look
   like comments, sidebars, ads, promotions, sharing, related items,
   navigation, menus, cookie or newsletter banners. A strong positive token
   (`article`, `main`) keeps an element despite a negative one.
2. If exactly one rich `<article>` (or `<main>`, or `[itemprop=articleBody]`)
   is present, it is used. Otherwise paragraph-like blocks (`p`, `pre`, `td`,
   `blockquote`, text-only `div`) of 25+ characters are scored by
   `1 + commas + min(chars/100, 3)`, the score going to the parent (full),
   grandparent (half) and further ancestors (divided by 3 per level), starting
   from tag and class/id weights. Scores are multiplied by `1 - link density`.
   The best container is chosen, a parent that gathers more is preferred, and
   siblings with a high enough score or clean paragraphs are included.
3. The content is rewritten into a small HTML subset (`p h2-h6 ul ol li
   blockquote pre code figure figcaption img a em strong br table tr td th`)
   with only `href`, `src`, `alt`, `title` kept; URLs are made absolute and
   only http, https, file (and `mailto:` links) survive. Text is escaped.
   Lazy-loaded images (`data-src`, `srcset`) are resolved, tracking pixels are
   dropped, link-heavy blocks and lists are dropped.
4. Metadata: title (og:title, else h1 or the shortened document title),
   byline (author meta, `rel=author`, `.byline`), site name (og:site_name or
   host), date (article:published_time, `time[datetime]`) and the lead image
   (og:image, shown only when the content does not show it).

`is_probably_readerable` (at least three paragraphs of 50+ characters outside
removed sections, 500+ characters in total, not link lists) is available for
callers that want to decide up front. The menu entry does not use it: a page
that is not an article gets a "Reader view not available" page with a link to
the original, because extraction needs the content thread and the menu is built
on the UI thread.

## Limits

* It is a heuristic with no learning and no site rules. Pages that are not
  articles (home pages, forums, shops, web apps) usually yield nothing or
  noise; pages whose text is spread across many short elements, or rendered
  only by scripts that did not finish, can yield too little.
* Class/id hints are English only.
* Multi-page articles are not followed. Comments are removed, not offered.
* Font size controls are not provided; page zoom (Ctrl +/-) applies.
* Layout tables used for page structure are flattened only when their cells
  are recognised as paragraphs.
