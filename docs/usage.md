# Usage

The desktop browser, the command line and the MCP server are the same
`rabbithole` binary. Build instructions are in the [README](../README.md#building).

## Desktop browser

```sh
rabbithole                       # opens about:home
rabbithole https://example.com
```

Keyboard: `Ctrl+L`/`F6` focus the URL bar, `Enter` navigate, `Esc` cancel,
`F5`/`Ctrl+R` reload, `Alt+←`/`Alt+→` or `Backspace` history, arrows /
`PageUp`/`PageDown`/`Space`/`Home`/`End` scroll, `Ctrl+T`/`Ctrl+W` tabs,
`Ctrl+F` find, `Ctrl+D` bookmark, `Ctrl+H` history, `Ctrl+J` downloads,
`Ctrl+Shift+J` JavaScript console, `Ctrl+Shift+X` open in the default
browser, `Ctrl+±` zoom, `F11` fullscreen, `Ctrl+Q` quit. Typing something
that is not a URL searches DuckDuckGo.

## Command line

```sh
# Headless screenshot (PNG)
rabbithole screenshot https://example.com -o example.png
rabbithole screenshot https://example.com --width 1024 --height 768 --full
rabbithole screenshot https://example.com --scroll 600 --no-images

# Readable text of a page (Markdown-ish)
rabbithole text https://example.com

# All links as "text<TAB>href"
rabbithole links https://example.com

# Parsed DOM and/or layout tree
rabbithole dump https://example.com --dom
rabbithole dump https://example.com --layout

# Evaluate JavaScript in the page after its own scripts ran
rabbithole js https://news.ycombinator.com/ 'document.querySelectorAll(".titleline").length'

# Every page command accepts --no-js, --wait <ms> and --verbose
rabbithole text https://example.com --no-js

rabbithole --help
```

## MCP server (Model Context Protocol)

`rabbithole mcp` speaks JSON-RPC 2.0 over stdio and exposes a browser built
for agents (see [docs/AI_INTERFACE.md](AI_INTERFACE.md) for the full
specification): a compact semantic snapshot with stable refs (`@e12`) instead
of HTML or screenshots, actions by ref that auto-wait and return a diff of
what changed, read mode, forms as a unit, network log with API hints, events
for dialogs/popups/downloads, iframes and shadow DOM flattened, hidden text
removed, page content fenced against prompt injection.

| Tool         | Purpose                                                              |
|--------------|----------------------------------------------------------------------|
| `open`       | Load a URL (or back/forward/reload) and return a snapshot             |
| `snapshot`   | Semantic tree with refs; expand one element; token budget             |
| `read`       | Main content as Markdown, links as refs                               |
| `find`       | Elements by text, role/name or CSS selector                           |
| `click`      | Click/hover by ref; `ref="cookies"` rejects a cookie banner           |
| `type`       | Type text with key events, press keys                                 |
| `fill`       | List forms, fill fields by label/name, validate and submit            |
| `scroll`     | Scroll, scroll until visible, load more                               |
| `screenshot` | PNG with refs drawn over interactive elements (on demand)             |
| `network`    | Requests, JSON response bodies, API hints                             |
| `tabs`       | Tabs/popups, contexts, downloads, session save/load                   |
| `debug`      | eval, console/errors, action log export, live view                    |

The same tools work from a shell: `rabbithole agent -c "open https://example.com" -c "read"`
or interactively (`rabbithole agent`). The MCP server, the headless
subcommands and the agent API send the same standard browser headers as the
GUI by default; `--bot` (or `open bot=true`) switches to the honest
`RabbitHoleBot` identity, which also respects `robots.txt`.

**Only the public web by default.** `rabbithole mcp` and `rabbithole agent`
refuse `localhost`, private network addresses and `file:` URLs. With a local
development server, start them with `--allow-local`; for local files, with
`--allow-file` (`--allow localhost` alone is not enough). `--allow d1,d2` limits
them to those domains. See
[Network and file access](AI_INTERFACE.md#network-and-file-access).

Claude Code:

```sh
claude mcp add rabbithole -- /path/to/rabbithole mcp
```

`--tools open,find,read,snapshot,click` after `mcp` offers only those tools, for
a shorter tool list; see [Choosing the tools](AI_INTERFACE.md#choosing-the-tools).

Claude Desktop (or any MCP client), in its `mcpServers` configuration:

```json
{
  "mcpServers": {
    "rabbithole": {
      "command": "/path/to/rabbithole",
      "args": ["mcp"]
    }
  }
}
```
