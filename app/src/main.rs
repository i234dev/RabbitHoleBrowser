//! RabbitHole Browser — a web browser written from scratch.
//!
//! Entry point: hand-rolled argument parsing dispatching to the GUI, the
//! headless CLI subcommands or the MCP server.

mod autocookies;
mod bookmarks;
mod cli;
mod commands;
mod gui;
mod history;
mod mcp;
mod profile;
mod scripting;
mod settings;
mod system_paths;

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "RabbitHole Browser — a web browser written from scratch (no Chromium/WebKit/Gecko)

USAGE:
    rabbithole [URL...]                    Open the graphical browser (no URL: restore the last session)
    rabbithole --private [URL...]          Open a private window (nothing is saved)
    rabbithole --new-window [URL...]       Open another window (does not restore the session)
    rabbithole screenshot <URL> [options]  Render a page headlessly to a PNG
    rabbithole diff <URL-A> <URL-B|PNG> [--out diff.png] [--width W] [--height H] [--tolerance T] [--max-percent P]
                                           Render two pages (or a page and a PNG) and compare them pixel by pixel
    rabbithole text <URL>                  Print the readable text of a page
    rabbithole reader <URL> [--dark] [-o FILE]
                                           Print (or write) the reader view of a page as HTML
    rabbithole links <URL>                 Print all links as `text<TAB>href`
    rabbithole dump <URL> [--dom] [--layout]
                                           Print the DOM and/or layout tree
    rabbithole cookies <URL>               Print the stored cookies that would be sent to URL
    rabbithole js <URL> <EXPRESSION>       Evaluate JavaScript in the loaded page and print the result
    rabbithole click <URL> <X> <Y>         Show what is under a viewport point and click it like a mouse
                                           (--scroll Y, --width/--height, --hit-only)
    rabbithole consent <URL> [--accept]    Detect the page's cookie-consent dialog and reject (or accept)
                                           it like the browser's automatic mode (--shot PREFIX saves
                                           before/after PNGs, --timeout S)
    rabbithole mcp [options]               Run as a Model Context Protocol server on stdio
    rabbithole agent [options] [-c CMD]... Agent tools from the shell (REPL on stdin without -c;
                                           --script FILE replays commands, --replay FILE.json checks a test)
    rabbithole ui-bench <URL> [--legacy]   Measure UI-thread stalls while a page loads (developer tool)
    rabbithole ui-session <SCRIPT> [--shots DIR]
                                           Drive the real browser UI state (tabs, omnibox, process swaps)
                                           from a script without a window (developer tool)
    rabbithole --help | --version

SCREENSHOT OPTIONS:
    -o, --output <FILE>   Output PNG path (default: screenshot.png)
    --width <PX>          Viewport width in CSS px (default: 1280)
    --height <PX>         Viewport height in CSS px (default: 800)
    --scale <F>           Device scale factor, e.g. 2 for HiDPI (default: 1)
    --full                Capture the whole page height (max 20000px)
    --scroll <PX>         Vertical scroll offset before capturing
    --no-images           Do not download images

AGENT / MCP OPTIONS:
    --bot                 Identify as RabbitHoleBot (honest bot User-Agent, no client hints) and
                          respect robots.txt; accepted by every headless subcommand. By default
                          every mode sends the same standard browser headers as the GUI
    --no-robots           With --bot: keep the bot identity but do not check robots.txt
    --ephemeral           In-memory profile (default: <profile>/agent, persistent)
    --profile <DIR>       Profile directory for the default context
    --allow <D1,D2>       Only load these domains (and their subdomains)
    --allow-local         Also reach localhost and private network addresses (blocked by default)
    --allow-file          Allow file: URLs (blocked by default; web pages can never read them)
    --tools <T1,T2>       Offer only these tools, e.g. open,find,read,snapshot,click (default: all);
                          the others are not listed and cannot be called
    --live                Serve a live view of the agent's tab on a local HTTP port
    --timeout <MS>        Cap of the auto-wait after loads and actions (default 5000)

COMMON OPTIONS (screenshot, text, links, dump, js):
    --no-js               Do not run page JavaScript
    --wait <MS>           Let timers run this long after load (default 1000 with JS)
    --verbose             Print the page's console output to stderr

JAVASCRIPT ENGINE (any mode):
    --jit=on|off          Baseline native-code compiler for hot functions (default on
                          when the build and platform support it; also RABBITHOLE_JIT=off)
    --jit-threshold=N     Hotness needed to compile (default 1000; 0 compiles everything)

The profile (cookies, history, bookmarks, session) lives in the platform
config directory under `rabbithole/` (override with RABBITHOLE_PROFILE).
";

/// Small blocks of script / layout threads come from size classes (see
/// `rabbithole_js::alloc`); everything else from the system allocator.
#[global_allocator]
static ALLOC: rabbithole_js::alloc::RhAlloc = rabbithole_js::alloc::RhAlloc;

fn main() -> ExitCode {
    // First: every role of this program loads libraries after this.
    #[cfg(windows)]
    if let Err(e) = system_paths::load_libraries_from_the_system_only() {
        let text = format!("RabbitHole cannot start: Windows did not accept the rule that loads libraries from the system directory only ({e}).");
        eprintln!("rabbithole: {text}");
        if opens_window(std::env::args().skip(1).find(|a| !a.starts_with("--jit")).as_deref()) {
            system_paths::show_start_failure(&text);
        }
        return ExitCode::FAILURE;
    }
    if let Some(mb) = std::env::var("RH_ALLOC_TRAP_MB").ok().and_then(|v| v.parse::<usize>().ok()) {
        rabbithole_js::alloc::trap_large_allocations(mb << 20);
    }
    if let Some(n) = std::env::var("RH_ALLOC_SAMPLE").ok().and_then(|v| v.parse::<usize>().ok()) {
        rabbithole_js::alloc::sample_start(n);
    }
    // Match the internal renderer entry point before GUI setup or thread starts.
    if std::env::args().nth(1).as_deref() == Some("--renderer") {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        return gui::ipc::renderer::main();
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            eprintln!("rabbithole: renderer processes are not supported on this platform");
            return ExitCode::FAILURE;
        }
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // JavaScript engine switches, read by every realm (set before any
    // thread starts).
    args.retain(|a| {
        if let Some(v) = a.strip_prefix("--jit=") {
            std::env::set_var("RABBITHOLE_JIT", v);
            false
        } else if let Some(v) = a.strip_prefix("--jit-threshold=") {
            std::env::set_var("RABBITHOLE_JIT_THRESHOLD", v);
            false
        } else {
            true
        }
    });
    // Headless subcommands use the standard browser identity (like the
    // GUI); `--bot` opts into the RabbitHoleBot identity + robots.txt.
    const HEADLESS: &[&str] = &["screenshot", "text", "reader", "links", "dump", "cookies", "js", "click"];
    if args.first().map(|a| HEADLESS.contains(&a.as_str()) || a == "diff" || a == "ui-bench" || a == "ui-session").unwrap_or(false) {
        // `--browser-headers` is the (now default) legacy spelling.
        args.retain(|a| a != "--browser-headers");
        if let Some(i) = args.iter().position(|a| a == "--bot") {
            args.remove(i);
            cli::set_bot(true);
        }
        if let Some(i) = args.iter().position(|a| a == "--no-robots") {
            args.remove(i);
            cli::set_no_robots(true);
        }
        // Nobody taps a page in a headless run: muted video starts by
        // itself, as in a headless Chrome, unless the caller set the variable.
        if std::env::var_os("RH_AUTOPLAY").is_none() && args.first().is_some_and(|a| HEADLESS.contains(&a.as_str()) || a == "diff") {
            std::env::set_var("RH_AUTOPLAY", "1");
        }
    }
    let headless = args.first().map(|a| HEADLESS.contains(&a.as_str()) || a == "agent" || a == "mcp").unwrap_or(false);
    if headless {
        return run_headless(args);
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("rabbithole: {msg}");
            ExitCode::FAILURE
        }
    }
}

/// Headless commands run on a worker thread with a large stack (deep
/// script recursion) and the process exits from the main thread without
/// tearing the worker's thread-locals down (script engine state is not
/// safe to destroy during process exit).
fn run_headless(args: Vec<String>) -> ExitCode {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("rabbithole-headless".into()).stack_size(256 << 20).spawn(move || {
        let r = run(&args);
        let _ = tx.send(r);
        loop {
            std::thread::park();
        }
    });
    if spawned.is_err() {
        eprintln!("rabbithole: cannot start the worker thread");
        return ExitCode::FAILURE;
    }
    let code = match rx.recv() {
        Ok(Ok(())) => 0,
        Ok(Err(msg)) => {
            eprintln!("rabbithole: {msg}");
            1
        }
        Err(_) => 101,
    };
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code)
}

/// A further window; `--from-page[=ORIGIN]` says its URLs are a page's links.
fn run_window(rest: &[String], private: bool) -> Result<(), String> {
    let from_page = rest.first().and_then(|arg| gui::from_page_arg(arg, private));
    let urls = rest[usize::from(from_page.is_some())..].to_vec();
    gui::run(urls, gui::GuiOptions { private, new_window: true, from_page })
}

/// Does a command line with this first argument open a window ([`run`])? The
/// others are tools, whose messages go to stderr alone.
#[cfg(any(windows, test))]
fn opens_window(first: Option<&str>) -> bool {
    const TOOLS: &[&str] = &["help", "version", "screenshot", "diff", "text", "reader", "links", "dump", "cookies", "js", "click", "consent", "mcp", "agent", "ui-bench", "ui-session"];
    match first {
        None | Some("--private" | "--incognito" | "--new-window") => true,
        Some(first) => !first.starts_with('-') && !TOOLS.contains(&first),
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let first = args.first().map(String::as_str);
    match first {
        None => gui::run(Vec::new(), gui::GuiOptions::default()),
        Some("--private") | Some("--incognito") => run_window(&args[1..], true),
        Some("--new-window") => run_window(&args[1..], false),
        Some("-h") | Some("--help") | Some("help") => {
            print!("{HELP}");
            Ok(())
        }
        Some("-V") | Some("--version") | Some("version") => {
            println!("rabbithole {VERSION}");
            Ok(())
        }
        Some("screenshot") => cli::screenshot(&args[1..]),
        Some("diff") => cli::diff(&args[1..]),
        Some("text") => cli::text(&args[1..]),
        Some("reader") => cli::reader(&args[1..]),
        Some("links") => cli::links(&args[1..]),
        Some("dump") => cli::dump(&args[1..]),
        Some("cookies") => cli::cookies(&args[1..]),
        Some("js") => cli::js(&args[1..]),
        Some("click") => cli::click(&args[1..]),
        Some("consent") => cli::consent(&args[1..]),
        Some("mcp") => mcp::serve(&args[1..]),
        Some("agent") => cli::agent(&args[1..]),
        Some("ui-bench") => gui::bench::run(&args[1..]),
        Some("ui-session") => gui::session::run(&args[1..]),
        Some(url) if url.starts_with('-') => Err(format!("unknown option `{url}` (try --help)")),
        Some(_) => gui::run(args.to_vec(), gui::GuiOptions::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::opens_window;

    #[test]
    fn only_command_lines_that_open_a_window_may_show_a_message() {
        for first in [None, Some("--private"), Some("--incognito"), Some("--new-window"), Some("https://example.com/"), Some("page.html")] {
            assert!(opens_window(first), "{first:?}");
        }
        for first in ["--renderer", "--version", "-h", "mcp", "agent", "js", "screenshot", "ui-session"] {
            assert!(!opens_window(Some(first)), "{first}");
        }
    }
}
