//! The user-agent stylesheet, modeled on the HTML standard's "Rendering"
//! section. Scripting is disabled in RabbitHole, so `noscript` renders.

/// HTML rendering, §15.3.7. These rules have user-agent origin only
/// in quirks mode. List-item descendants of a list inherit as usual.
pub const QUIRKS_CSS: &str = r#"
@namespace html "http://www.w3.org/1999/xhtml";
html|li { list-style-position: inside; }
html|li :is(html|dir, html|menu, html|ol, html|ul) { list-style-position: outside; }
:is(html|dir, html|menu, html|ol, html|ul) :is(html|dir, html|menu, html|ol, html|ul, html|li) { list-style-position: unset; }
"#;

pub const UA_CSS: &str = r#"
@namespace html "http://www.w3.org/1999/xhtml";
/* ---- hidden elements ---- */
[hidden], area, base, basefont, datalist, head, link, meta, noembed, noframes,
param, rp, script, style, template, title, dialog:not([open]) { display: none; }
slot { display: contents; }
input[type=hidden i] { display: none !important; }

/* ---- the page ---- */
html { display: block; color: CanvasText; }
body { display: block; margin: 8px; }

/* ---- flow content ---- */
address, blockquote, center, div, figure, figcaption, footer, form, header, hr,
legend, listing, main, p, plaintext, pre, search, xmp, article, aside, h1, h2,
h3, h4, h5, h6, hgroup, nav, section, dir, dd, dl, dt, menu, ol, ul, details,
summary, fieldset, optgroup, option, marquee, frameset, frame { display: block; }

html|li { display: list-item; text-align: match-parent; }
summary { cursor: pointer; }

blockquote, figure, dl, listing, plaintext, pre, xmp, ol, ul, menu, dir,
h4, p { margin-block: 1em; }
blockquote, figure { margin-inline: 40px; }
address { font-style: italic; }
listing, plaintext, pre, xmp { font-family: monospace; white-space: pre; tab-size: 8; }
dd { margin-inline-start: 40px; }
ol, ul, menu, dir { padding-inline-start: 40px; }
ol, ul, menu { counter-reset: list-item; }
ol { list-style-type: decimal; }
ul, menu, dir { list-style-type: disc; }
:is(dir, menu, ol, ul) :is(dir, menu, ul) { list-style-type: circle; }
:is(dir, menu, ol, ul) :is(dir, menu, ol, ul) :is(dir, menu, ul) { list-style-type: square; }
:is(dir, dl, menu, ol, ul) :is(dir, dl, menu, ol, ul) { margin-block: 0; }

h1 { font-size: 2em; font-weight: bold; margin-block: 0.67em; }
h2 { font-size: 1.5em; font-weight: bold; margin-block: 0.83em; }
h3 { font-size: 1.17em; font-weight: bold; margin-block: 1em; }
h4 { font-size: 1em; font-weight: bold; margin-block: 1.33em; }
h5 { font-size: 0.83em; font-weight: bold; margin-block: 1.67em; }
h6 { font-size: 0.67em; font-weight: bold; margin-block: 2.33em; }

hr { color: gray; border-style: solid; border-width: 1px; margin: 0.5em auto; overflow: hidden; }
fieldset { margin: 0 2px; padding: 0.35em 0.75em 0.625em; border: 2px groove #c0c0c0; }
legend { padding: 0 2px; }
center { text-align: -webkit-center; }

/* ---- phrasing content ---- */
cite, dfn, em, i, var { font-style: italic; }
b, strong { font-weight: bold; }
code, kbd, samp, tt { font-family: monospace; }
big { font-size: 1.17em; }
small { font-size: 0.83em; }
sub { vertical-align: sub; font-size: 0.83em; }
sup { vertical-align: super; font-size: 0.83em; }
sub, sup { line-height: normal; }
ins, u { text-decoration: underline; }
abbr[title] { text-decoration: underline; }
del, s, strike { text-decoration: line-through; }
mark { background-color: yellow; color: black; }
q, ruby, rt, rb, span, font, bdi, bdo, wbr, abbr, time, data, output, label { display: inline; }
nobr { white-space: nowrap; }
br { display: inline; }

a:any-link { color: light-dark(#0000ee, #9e9eff); text-decoration: underline; cursor: pointer; }
a:any-link img { border-color: light-dark(#0000ee, #9e9eff); }
q::before { content: open-quote; }
q::after { content: close-quote; }
abbr[title] { text-decoration: underline dotted; }
blink { text-decoration: none; }
[dir=rtl i] { direction: rtl; }
[dir=ltr i] { direction: ltr; }
bdo[dir=rtl i] { direction: rtl; }
address, blockquote, center, div, figure, figcaption, footer, form, header, hr, legend, listing, main, p, plaintext, pre, search, xmp { unicode-bidi: isolate; }
bdi, output, [dir] { unicode-bidi: isolate; }
bdo, bdo[dir] { unicode-bidi: isolate-override; }
textarea[dir=auto i], pre[dir=auto i] { unicode-bidi: plaintext; }

/* ---- tables ---- */
table { display: table; box-sizing: border-box; text-indent: 0; border-spacing: 2px; border-collapse: separate; }
caption { display: table-caption; text-align: center; }
colgroup, colgroup[hidden] { display: table-column-group; }
col, col[hidden] { display: table-column; }
thead, thead[hidden] { display: table-header-group; }
tbody, tbody[hidden] { display: table-row-group; }
tfoot, tfoot[hidden] { display: table-footer-group; }
tr, tr[hidden] { display: table-row; }
/* The rendering section of HTML: rows and cells take their group's alignment. */
thead, tbody, tfoot, table > tr { vertical-align: middle; }
tr, td, th { vertical-align: inherit; }
td, th { display: table-cell; padding: 1px; }
th { font-weight: bold; text-align: -internal-center; }
table[border]:not([border="0"]) td, table[border]:not([border="0"]) th { border: 1px solid #a0a0a0; }
table[border]:not([border="0"]) { border: 1px solid #808080; }

/* ---- form controls ----
   Geometry and colors of Blink's (refreshed) controls. Blink lays text
   fields and buttons out with a 2px border of which it paints 1px; here
   the border is 1px and the padding 1px larger, which gives the same
   boxes (a 13.333px text field is 21px tall). Checkboxes, radios, sliders,
   progress bars and meters are painted natively (layout's widgets.rs). */
input, select, button, textarea {
  display: inline-block; margin: 0; font-family: sans-serif; font-size: 13.333px; font-style: normal;
  font-weight: normal; line-height: normal; letter-spacing: normal; word-spacing: normal;
  text-transform: none; text-indent: 0; text-align: start; text-decoration: none; text-shadow: none;
  color: FieldText; appearance: auto; text-overflow: clip;
}
input, select, textarea { white-space: nowrap; overflow: hidden; }
html|input:not([type=range i], [type=checkbox i], [type=radio i]) { overflow: clip; }
input { border: 1px solid #767676; padding: 2px 3px; background-color: Field; cursor: text; }
input[type=search i] { box-sizing: border-box; }
input[type=date i], input[type=week i], input[type=time i], input[type=month i],
input[type=datetime-local i], input[type=number i] { inline-size: 11em; }
input[type=checkbox i], input[type=radio i] {
  box-sizing: border-box; width: 13px; height: 13px; padding: 0; border: none;
  background-color: transparent; margin: 3px 3px 3px 4px; cursor: default; overflow: visible;
}
input[type=radio i] { margin: 3px 3px 0 5px; }
input[type=range i] {
  box-sizing: border-box; inline-size: 129px; block-size: 16px; margin: 2px; padding: 0; border: none;
  background-color: transparent; color: light-dark(#101010, #ffffff); cursor: default;
}
input[type=color i] {
  box-sizing: border-box; inline-size: 50px; block-size: 27px; padding-block: 1px; padding-inline: 2px; border: 1px solid ButtonBorder;
  background-color: ButtonFace; color: ButtonText; cursor: default;
}
input[type=file i] { width: auto; padding: 0; border: none; background-color: transparent; color: inherit; cursor: default; }
input[type=file i]::file-selector-button {
  border: 1px solid #767676; border-radius: 2px; background-color: light-dark(#efefef, #6b6b6b); color: light-dark(black, white); padding: 1px 6px;
  margin: 0 4px 0 0; white-space: pre; text-align: center; font: inherit; cursor: default;
}
input[type=image i] { border: none; padding: 0; background-color: transparent; width: auto; height: auto; cursor: pointer; }
input[type=submit i], input[type=button i], input[type=reset i], button {
  box-sizing: border-box; border: 1px solid ButtonBorder; background-color: ButtonFace; color: ButtonText; padding: 2px 7px;
  width: auto; height: auto; text-align: center; cursor: pointer; user-select: none;
}
input[type=submit i], input[type=button i], input[type=reset i] { white-space: pre; }
button:hover, input[type=submit i]:hover, input[type=button i]:hover, input[type=reset i]:hover, input[type=color i]:hover { background-color: light-dark(#e5e5e5, #7b7b7b); border-color: light-dark(#4f4f4f, #b0b0b0); }
button:active, input[type=submit i]:active, input[type=button i]:active, input[type=reset i]:active, input[type=color i]:active { background-color: light-dark(#f5f5f5, #616161); border-color: light-dark(#8d8d8d, #8d8d8d); }
select {
  box-sizing: border-box; border: 1px solid #767676; background-color: Field;
  padding: 1px 0 1px 4px; white-space: pre; cursor: default;
}
select[multiple], select[size]:not([size="1"]):not([size="0"]):not([size=""]) { padding: 0; }
textarea {
  font-family: monospace; border: 1px solid #767676; padding: 2px; background-color: Field;
  width: calc(20ch + 15px); white-space: pre-wrap; overflow-wrap: break-word; resize: both; overflow: auto; cursor: text;
}
input::placeholder, textarea::placeholder { color: light-dark(#757575, #a9a9a9); }
input:hover, textarea:hover, select:hover { border-color: light-dark(#4f4f4f, #b0b0b0); }
input:disabled, textarea:disabled, select:disabled { color: light-dark(#6d6d6d, #aaaaaa); background-color: rgba(239, 239, 239, 0.3); border-color: rgba(118, 118, 118, 0.3); cursor: default; }
button:disabled, input[type=submit i]:disabled, input[type=button i]:disabled, input[type=reset i]:disabled {
  color: light-dark(rgba(16, 16, 16, 0.3), rgba(255, 255, 255, 0.4)); background-color: rgba(239, 239, 239, 0.3); border-color: rgba(118, 118, 118, 0.3);
}
input[type=checkbox i]:disabled, input[type=radio i]:disabled, input[type=range i]:disabled, input[type=file i]:disabled { background-color: transparent; }
:focus-visible { outline: 2px solid light-dark(#101010, #ffffff); outline-offset: 1px; }
/* An editable viewport uses its caret as the default focus indicator. */
:root:read-write:focus-visible { outline: none; }
input:focus-visible, textarea:focus-visible, select:focus-visible { outline-offset: 0; }
label { cursor: default; }
optgroup, option { display: block; }
select option { display: none; }
progress, meter { display: inline-block; box-sizing: border-box; block-size: 1em; vertical-align: -0.2em; appearance: auto; }
progress { inline-size: 10em; }
meter { inline-size: 5em; }

/* ---- embedded content ---- */
img, video, audio, canvas, embed, iframe, svg, math, picture, source { display: inline-block; }
picture, source { display: inline; }
img { vertical-align: baseline; }
svg:not(:root) { overflow: hidden; }
img, video, canvas, embed, object, iframe { overflow: clip; overflow-clip-margin: content-box; }
iframe { border: 2px solid #c0c0c0; }
video { object-fit: contain; }
audio { display: none; }
audio[controls] { display: inline-block; width: 300px; height: 54px; background-color: light-dark(#f1f3f4, #292a2d); }

/* ---- misc ---- */
details > summary:first-of-type { display: list-item; counter-increment: list-item 0; list-style: disclosure-closed inside; }
details[open] > summary:first-of-type { list-style-type: disclosure-open; }
details:not([open]) > :not(summary) { display: none; }
marquee { display: block; overflow: hidden; white-space: nowrap; text-align: initial; }
dialog { display: block; position: absolute; inset-inline: 0; width: fit-content; height: fit-content; margin: auto; border: solid; padding: 1em; background-color: Canvas; color: CanvasText; }
dialog:modal { position: fixed; inset-block: 0; max-width: calc(100% - 6px - 2em); max-height: calc(100% - 6px - 2em); overflow: auto; visibility: visible; }
html|*[popover]:not(:popover-open):not(html|dialog[open]) { display: none; }
html|*:popover-open { position: fixed; inset: 0; width: fit-content; height: fit-content; margin: auto; border: solid; padding: 0.25em; overflow: auto; color: CanvasText; background-color: Canvas; }
html|dialog:popover-open { display: block; }
::backdrop { position: fixed; inset: 0; }
:fullscreen, dialog:modal { interactivity: auto; }
[inert] { interactivity: inert; }
:popover-open::backdrop { pointer-events: none !important; background: transparent; }
dialog:modal::backdrop { background: rgba(0, 0, 0, 0.1); }
:fullscreen:not(:root) { object-fit: contain; position: fixed !important; inset: 0 !important; margin: 0 !important; box-sizing: border-box !important; min-width: 0 !important; max-width: none !important; min-height: 0 !important; max-height: none !important; width: 100% !important; height: 100% !important; transform: none !important; }
iframe:fullscreen { border: none !important; padding: 0 !important; }
:fullscreen:not(:root)::backdrop { background: black; }
::marker { unicode-bidi: isolate; font-variant-numeric: tabular-nums; white-space: pre; text-transform: none; text-indent: 0 !important; }
hr[color], hr[noshade] { border-style: solid; }
textarea[cols] { width: auto; }
textarea[rows] { height: auto; }
ruby { display: inline; }
rt { display: inline; font-size: 50%; text-emphasis: none; }
rp { display: none; }
pre, code, kbd, samp, tt { text-autospace: no-autospace; }
mi { text-transform: math-auto; }
mi[mathvariant="normal" i] { text-transform: none; }
noscript { display: inline; }
@media (scripting: enabled) { noscript { display: none !important; } }

/* ---- view transitions (CSS View Transitions 1 §6) ---- */
:root { view-transition-name: root; }
:root::view-transition { position: absolute; inset: 0; display: block; }
:root::view-transition-group(*) {
  position: absolute; top: 0; left: 0; display: block;
  animation-duration: 0.25s; animation-fill-mode: both;
}
:root::view-transition-group-children(*) { position: absolute; inset: 0; display: block; }
:root::view-transition-image-pair(*) {
  position: absolute; inset: 0; display: block; isolation: isolate;
  animation-duration: inherit; animation-fill-mode: inherit; animation-delay: inherit;
  animation-timing-function: inherit; animation-iteration-count: inherit; animation-direction: inherit;
}
:root::view-transition-old(*), :root::view-transition-new(*) {
  position: absolute; inset-block-start: 0; inline-size: 100%; block-size: auto; display: block;
  mix-blend-mode: plus-lighter;
  animation-duration: inherit; animation-fill-mode: inherit; animation-delay: inherit;
  animation-timing-function: inherit; animation-iteration-count: inherit; animation-direction: inherit;
}
:root::view-transition-old(*):only-child, :root::view-transition-new(*):only-child { mix-blend-mode: normal; }
"#;
