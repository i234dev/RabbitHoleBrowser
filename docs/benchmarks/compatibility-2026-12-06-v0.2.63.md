# RabbitHole 0.2.63 compatibility checks

These checks cover the 0.2.63 delivery on top of 0.2.62 (`2e822a1e`): the
Fullscreen API, CSS box alignment and sizing, Web Animations, and Content
Security Policy for styles with frame-ancestors and the Reporting API. The
[full WPT testharness run](wpt-2026-12-06-v0.2.63.md) of the integration
`51647c4f` is recorded separately.

## Fullscreen API

`requestFullscreen()` and `exitFullscreen()` were stubs. WPT
`fullscreen`, native server, WSL2 x86-64, 5 December 2026: 149 / 248 for
0.2.62, 210 / 248 with the implementation. The remaining failures are
tentative permission tests, the historical page (prefixed `webkit` names are
kept for compatibility), interface details, cross-origin frames and timing
corner cases.

## CSS box alignment and sizing

WPT `831baf28`, native server, WSL2 x86-64, 5–6 December 2026, `ci`
profile, A/B against the 0.2.62 build. In css/css-align, css/css-sizing,
css/css-position, css/css-flexbox, css/css-grid and CSS2 normal-flow,
positioning and abspos: 30,472 to 31,735 subtests and 4,392 to 4,426
reftests, none lost. css/css-align went from 80.3 % to 97.7 % and
css/css-sizing from 85.0 % to 89.1 %.

## Web Animations

The animations branch (`8b65fa49`), same conditions: web-animations,
css/css-animations and css/css-transitions 6,785 to 7,348 of 9,288; twelve
further CSS directories 23,397 to 24,126; CSS reftests 17,221 to 17,223;
none lost.

## Content Security Policy for styles, frame-ancestors, Reporting API

The network branch (`56d3a191`), `--wptserve`, 6 December 2026, against
0.2.62: content-security-policy 3,473 to 3,551 of 4,408, reporting 26 to 49
of 92, x-frame-options 48 to 61 of 157, subresource-integrity 232 to 238 of
449. Its record is [wpt-net-apis-2026-12-06.md](wpt-net-apis-2026-12-06.md).
