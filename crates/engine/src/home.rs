//! The built-in `about:home` page.

pub const HOME_HTML: &str = concat!(
    r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>RabbitHole</title>
<style>
  body { margin: 0; background: #090f19; color: #f0f7f9; font-family: "RabbitHole UI", sans-serif; }
  .hero { text-align: center; padding: 56px 24px 36px 24px; }
  .hero svg { display: block; width: 176px; height: 176px; margin: 0 auto 20px auto; }
  .hero h1 { font-family: "RabbitHole Display", "RabbitHole UI", sans-serif; font-size: 44px; font-weight: bold; margin: 0 0 8px 0; letter-spacing: 0; }
  .hero p { margin: 0; font-size: 18px; color: #9baebd; }
  .hero .tag { display: inline-block; background: #111d2a; color: #9baebd; border: 1px solid #243746; padding: 4px 14px; border-radius: 14px; font-size: 13px; margin-top: 22px; }
  main { max-width: 820px; margin: 0 auto; padding: 8px 32px 24px 32px; }
  h2 { font-family: "RabbitHole Display", "RabbitHole UI", sans-serif; font-size: 20px; font-weight: bold; border-bottom: 1px solid #243746; padding-bottom: 6px; margin-top: 36px; }
  .cards { display: flex; }
  .card { background: #111d2a; border: 1px solid #243746; border-radius: 10px; padding: 14px 16px; margin: 8px; width: 33%; }
  .card h3 { margin: 0 0 6px 0; font-size: 16px; }
  .card p { margin: 0; font-size: 14px; color: #9baebd; }
  a { color: #70edb0; text-decoration: none; }
  ul.links li { margin: 6px 0; }
  code { background: #111d2a; border: 1px solid #243746; padding: 1px 5px; border-radius: 4px; font-family: monospace; }
  .lede { color: #9baebd; font-size: 15px; line-height: 1.5; text-align: center; }
  .footer { margin-top: 40px; font-size: 13px; color: #9baebd; text-align: center; }
  table { border-collapse: collapse; margin: 12px 0; }
  td, th { border: 1px solid #243746; padding: 6px 12px; text-align: left; }
  th { background: #111d2a; }
  .measurements { width: 100%; font-size: 14px; }
  .measurements th, .measurements td { padding: 9px 10px; vertical-align: top; }
  .measurements tbody th { width: 19%; background: #0f1824; }
  .measurements .result { font-weight: bold; width: 23%; }
  .measurements .source { display: block; color: #9baebd; font-size: 11px; margin-top: 4px; overflow-wrap: anywhere; }
  .measurements .source a { color: #9baebd; text-decoration: underline; }
  .speedometer tbody th { width: 16%; }
  .speedometer .result { width: 20%; }
  .speedometer .versions { display: block; color: #9baebd; font-size: 12px; font-weight: normal; margin-top: 2px; }
  .measurement-note { color: #9baebd; font-size: 14px; line-height: 1.5; }
  @media (max-width: 640px) {
    .hero { padding: 36px 16px 24px 16px; }
    .hero svg { width: 136px; height: 136px; }
    main { padding: 8px 16px 16px 16px; }
    .measurements thead { display: none; }
    .measurements, .measurements tbody, .measurements tr, .measurements th, .measurements td { display: block; width: auto; }
    .measurements { font-size: 13px; margin: 8px 0; }
    .measurements tr { background: #111d2a; border: 1px solid #243746; border-radius: 8px; margin: 0 0 10px 0; padding: 10px 12px; }
    .measurements th, .measurements td, .measurements tbody th { border: none; background: none; padding: 0; width: auto; }
    .measurements tbody th { font-size: 15px; margin-bottom: 4px; }
    .measurements .result, .speedometer .result { font-size: 15px; margin-bottom: 4px; width: auto; }
    .speedometer tbody th { width: auto; }
    .measurements .measured, .measurements .pairs { color: #9baebd; margin-top: 2px; }
    .measurements .scope { margin-top: 6px; }
    .measurements .measured::before { content: "Measured "; }
    .measurements .pairs::before { content: "Pairs: "; }
    .cards { display: block; }
    .card { width: auto; }
  }
</style>
</head>
<body>
<div class="hero">
  "#,
    include_str!("home-symbol.svg"),
    r#"
  <h1>RabbitHole</h1>
  <p>A different way into the web.</p>
  <span class="tag" id="build-version">v"#,
    include_str!(concat!(env!("OUT_DIR"), "/home-version.txt")),
    r#" &middot; own HTML, CSS, JavaScript and rendering engines</span>
</div>
<main>
  <p class="lede">A web browser written from scratch. No Chromium, no WebKit, no Gecko, no webview.</p>
  <p class="lede"><a href="https://rabbitholebrowser.org/">RabbitHole website</a> &middot; <a href="https://rhengine.com/">RHEngine website</a></p>
  <h2>Compatibility</h2>
  <p class="measurement-note">The latest recorded results included in this build. Percentages apply to the listed test corpora; they do not guarantee that every site works. Dates identify measurements, not the browser build date.</p>
"#,
    include_str!(concat!(env!("OUT_DIR"), "/home-metrics.html")),
    r#"
  <p class="measurement-note">The JavaScript JIT is on by default in the Windows and Linux x86-64, macOS Apple silicon, and Android arm64 builds. Experimental WebGL and Service Worker features have focused tests.</p>
  <h2>Speedometer 3.1</h2>
  <p class="measurement-note">Each row compares two releases, named below the ratio, on the same machine, in alternating pairs of runs. The older one is 0.2.78, the last release measured before 0.2.83; the releases in between were not measured. The ratio is the median of the per-pair score ratios, newer over older: above 1 means faster. Ratios are not comparable between platforms or with other browsers.</p>
"#,
    include_str!(concat!(env!("OUT_DIR"), "/home-speedometer.html")),
    r#"
  <h2>Try a few pages</h2>
  <ul class="links">
    <li><a href="https://example.com/">example.com</a> &ndash; the classic</li>
    <li><a href="https://en.wikipedia.org/wiki/Web_browser">Wikipedia: Web browser</a></li>
    <li><a href="https://news.ycombinator.com/">Hacker News</a></li>
    <li><a href="https://lite.duckduckgo.com/lite/">DuckDuckGo Lite</a> &ndash; search without JavaScript</li>
    <li><a href="https://www.gnu.org/">gnu.org</a></li>
    <li><a href="https://github.com/i234dev/RabbitHoleBrowser">RabbitHole on GitHub</a></li>
  </ul>

  <h2>What is rendering this page</h2>
  <div class="cards">
    <div class="card"><h3>HTML</h3><p>A WHATWG-style tokenizer and a forgiving tree builder with implied tags and scope handling.</p></div>
    <div class="card"><h3>CSS</h3><p>Tokenizer, selectors with specificity, media queries, cascade and inheritance.</p></div>
    <div class="card"><h3>Layout &amp; paint</h3><p>Block, inline, float, flex, grid and table layout, painted by a software rasterizer with anti-aliased text.</p></div>
  </div>

  <h2>Keyboard</h2>
  <table>
    <tr><th>Keys</th><th>Action</th></tr>
    <tr><td><code>Ctrl+L</code></td><td>Focus the address bar</td></tr>
    <tr><td><code>Enter</code></td><td>Go (plain words search DuckDuckGo)</td></tr>
    <tr><td><code>Alt+&larr;</code> / <code>Alt+&rarr;</code></td><td>Back / forward</td></tr>
    <tr><td><code>F5</code></td><td>Reload</td></tr>
    <tr><td><code>Space</code>, <code>PageDown</code>, arrows</td><td>Scroll</td></tr>
  </table>

  <p>There is also a command line: <code>rabbithole text &lt;url&gt;</code>, <code>rabbithole screenshot &lt;url&gt;</code>, and an MCP server with <code>rabbithole mcp</code>.</p>
  <p class="footer">RabbitHole is licensed under the <a href="https://www.apache.org/licenses/LICENSE-2.0">Apache License 2.0</a>. This page is rendered by RabbitHole's own browser engines.</p>
</main>
</body>
</html>
"#
);
