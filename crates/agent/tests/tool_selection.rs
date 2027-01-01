//! `Config::tools`: what is left out cannot be called on any path, and no
//! reply advises it.
use std::time::Duration;

use rabbithole_agent::{call, Agent, Config, ToolSet, TOOLS};
use serde_json::{json, Value};

const READING: &str = "open,find,read,snapshot,click";

fn agent(tools: &str) -> Agent {
    Agent::new(Config { settle_cap: Duration::from_secs(2), tools: ToolSet::parse(tools).unwrap(), ..Config::default() })
}

fn page(html: &str) -> String {
    format!("data:text/html,{}", html.replace('%', "%25").replace('#', "%23"))
}

fn text(agent: &mut Agent, tool: &str, args: Value) -> String {
    match call(agent, tool, &args) { Ok(out) => out.text, Err(error) => error }
}

/// What a reply says itself, without the page content between fences.
fn ours(reply: &str) -> String {
    reply.split("⟦page ").enumerate().map(|(i, part)| if i == 0 { part } else { part.split_once("⟦/page ").map_or("", |(_, rest)| rest) }).collect()
}

/// A page that sets off most of the advice: long text, many forms,
/// a script error, unseen and shortened text, a cut list, a cookie banner.
fn busy_page() -> String {
    let forms: String = (0..8).map(|i| format!("<form><input name=f{i}><button>Go {i}</button></form>")).collect();
    let items: String = (0..60).map(|i| format!("<li><a href='/{i}'>Item number {i}</a></li>")).collect();
    page(&format!("<title>Busy</title><main><h1>Title</h1><p>{}</p><p style='opacity:0'>Later</p><ul>{items}</ul>{forms}\
        <button id=tint onclick=\"this.parentNode.lastChild.style.background='red'\">Tint</button>\
        <button id=fail onclick=\"document.title='x';null.x\">Fail</button>\
        <button id=pop onclick=\"window.open('https://popup.test/{}')\">Pop</button>\
        <button id=grow onclick=\"for(let i=0;i<50;i++){{let p=document.createElement('p');p.textContent='new '+i;this.parentNode.append(p)}}\">Grow</button>\
        <button id=twin>A</button><button id=twin>B</button><div style='height:600px'></div></main>\
        <div role=dialog style='position:fixed;left:0;right:0;bottom:0;height:90px;background:white'>We use cookies to improve your experience. <button>Accept all</button><button>Reject all</button></div>",
        "Plain words of a long paragraph. ".repeat(120), "a".repeat(150)))
}

/// Calls that hide nothing behind a fence when they fail or end.
fn replies(agent: &mut Agent, url: &str) -> Vec<String> {
    let mut all = vec![text(agent, "read", json!({})), text(agent, "find", json!({ "text": "x" })), text(agent, "click", json!({ "ref": "@e1" }))];
    for (tool, args) in [
        ("open", json!({ "url": url })),
        ("open", json!({ "url": url, "find": "Item number 3" })),
        ("snapshot", json!({ "max_tokens": 100 })),
        ("snapshot", json!({})),
        ("read", json!({ "max_tokens": 100 })),
        ("read", json!({ "ref": "@e9999" })),
        ("find", json!({ "text": ["Title", "absent"] })),
        ("find", json!({ "selector": "p:contains(x)" })),
        ("click", json!({ "selector": "p:contains(x)" })),
        ("click", json!({ "selector": "#twin" })),
        ("click", json!({ "ref": "@e9999" })),
        ("click", json!({ "ref": "@f99" })),
        ("click", json!({ "selector": "#tint" })),
        ("click", json!({ "selector": "#tint", "until": "Title" })),
        ("click", json!({ "selector": "#fail" })),
        ("click", json!({ "selector": "#pop" })),
        ("click", json!({ "selector": "#grow" })),
        ("open", json!({ "url": page("<form><input type=password name=p></form>") })),
        ("open", json!({ "url": page("<title>Empty</title>") })),
        ("snapshot", json!({})),
        ("click", json!({ "ref": "@e1" })),
    ] {
        all.push(text(agent, tool, args));
    }
    all
}

/// Each tool, and words of ours that only make sense with it.
const ADVICE: &[(&str, &[&str])] = &[
    ("open", &["call open"]),
    ("snapshot", &["new snapshot", "a snapshot", "snapshot ref", "snapshot shows", "and snapshot"]),
    ("read", &["read gives", "read shows", "use read", "read max_tokens", "; read or", "read, find"]),
    ("find", &["find locates", "use find", "with find", "gone=true", "find and", "find gives"]),
    ("click", &["click ref"]),
    ("fill", &["fill ref", "fill lists", "with fill"]),
    ("screenshot", &["screenshot"]),
    ("network", &["network"]),
    ("tabs", &["tabs action"]),
    ("debug", &["debug"]),
];

#[test]
fn replies_do_not_advise_a_tool_that_is_not_there() {
    let url = busy_page();
    let hidden = |tools: &str| {
        let mut agent = agent(tools);
        let set = agent.cfg.tools;
        for reply in replies(&mut agent, &url) {
            // The refusal itself names the tool that was asked for.
            if reply.starts_with("tool not enabled: ") { continue; }
            // The notes inside the fence (summary lines, overlays) count too.
            for (tool, words) in ADVICE.iter().filter(|(tool, _)| !set.has(tool)) {
                for word in *words { assert!(!reply.contains(word), "{tools}: `{word}` ({tool}) in: {reply}"); }
            }
        }
    };
    for tools in [READING, "open,read", "open,find,click", "open,click", "open"] { hidden(tools); }
}

/// The same calls with every tool do give the advice, so the test above looks
/// at replies that had something to leave out.
#[test]
fn the_full_set_still_advises() {
    let all = replies(&mut agent(&TOOLS.join(",")), &busy_page()).join("\n");
    let missing: Vec<&str> = ["call open with a url first", "debug console=true", "tabs action=switch", "fill ref=@f", "(fill lists them all)", "screenshot to see it", "read, find and snapshot give them",
        "(dismiss: click ref=\"cookies\" rejects)", "Summary only: find locates facts on it with context; read gives", "expand a section with snapshot ref=@eN, or use read for the main text.",
        "read or network may still help", "use find to inspect refs", "with find text=", "or use gone=true", "Take a new snapshot", "take a snapshot to get current refs", "list forms with fill", "snapshot ref=\"changes\""]
        .into_iter().filter(|words| !all.contains(words)).collect();
    assert!(missing.is_empty(), "missing: {missing:?}");
}

#[test]
fn a_popup_gives_its_whole_address_when_there_is_no_tabs_tool() {
    let mut agent = agent(READING);
    text(&mut agent, "open", json!({ "url": busy_page() }));
    let reply = text(&mut agent, "click", json!({ "selector": "#pop" }));
    assert!(ours(&reply).contains(&format!("https://popup.test/{} (open this url to see it)", "a".repeat(150))), "{reply}");
}

/// What a reply says itself about each of four rare cases: a download, a list
/// cut by the snapshot, content that came from an API, and a script that asks
/// to navigate between two calls.
fn rare_replies(tools: &str) -> [String; 4] {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("rh-tool-selection-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    let items: String = (0..60).map(|i| format!("<li><a href='/{i}'>Item number {i}</a></li>")).collect();
    std::fs::write(dir.join("index.html"), format!("<main><a id=file href=/file.bin>File</a><button id=more onclick=\"fetch('/posts.json').then(r=>r.json()).then(d=>d.forEach(t=>{{let p=document.createElement('p');p.textContent=t;document.querySelector('main').append(p)}}))\">More</button><ul>{items}</ul></main>")).unwrap();
    std::fs::write(dir.join("posts.json"), r#"["Rabbits in the snow", "Carrots of the season", "Very deep burrows"]"#).unwrap();
    std::fs::write(dir.join("file.bin"), [0u8; 100]).unwrap();
    // Later than the wait after loading looks ahead.
    std::fs::write(dir.join("later.html"), "<title>Later</title><p>Text</p><script>setTimeout(()=>{location.href='/index.html'},1500)</script>").unwrap();
    let base = rabbithole_engine::reftest::serve_dir(dir.clone()).unwrap();
    let mut agent = Agent::new(Config { settle_cap: Duration::from_secs(3), allow_local: true, tools: ToolSet::parse(tools).unwrap(), ..Config::default() });
    let url = format!("{base}index.html");
    text(&mut agent, "open", json!({ "url": url }));
    let api = text(&mut agent, "click", json!({ "selector": "#more" }));
    assert!(api.contains("Very deep burrows"), "{api}");
    let download = text(&mut agent, "click", json!({ "selector": "#file" }));
    let snapshot = text(&mut agent, "open", json!({ "url": url, "max_tokens": 200 }));
    let list = snapshot.split("expand ").nth(1).unwrap_or_else(|| panic!("no cut list: {snapshot}"));
    let list: String = list.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '@').collect();
    let cut = text(&mut agent, "click", json!({ "ref": list }));
    text(&mut agent, "open", json!({ "url": format!("{base}later.html") }));
    std::thread::sleep(Duration::from_millis(1700));
    let background = text(&mut agent, "click", json!({ "selector": "#none" }));
    let _ = std::fs::remove_dir_all(&dir);
    [download, cut, api, background].map(|reply| ours(&reply))
}

#[test]
fn rare_replies_advise_only_the_tools_on_offer() {
    let [download, cut, api, background] = rare_replies(&TOOLS.join(","));
    assert!(download.contains("not saved. Save it with tabs action=download id=1 path=FILE."), "{download}");
    assert!(cut.contains("is a truncated list, not a control; use snapshot ref=@e"), "{cut}");
    assert!(api.contains("API hint: ") && api.contains("with network id="), "{api}");
    assert!(background.contains("Background script requested navigation to ") && background.contains("/index.html; follow with debug follow=true."), "{background}");

    let [download, cut, api, background] = rare_replies("open,find,read,click");
    assert!(download.contains("Download #1 offered: ") && download.trim_end().ends_with("— not saved."), "{download}");
    assert!(cut.ends_with("is a truncated list, not a control"), "{cut}");
    assert!(!api.contains("API hint") && !api.contains("network"), "{api}");
    assert!(background.contains("Background script requested navigation to ") && background.contains("/index.html.") && !background.contains("debug"), "{background}");
    // The usual five keep the advice they can follow.
    assert!(rare_replies(READING)[1].contains("use snapshot ref=@e"));
}

#[test]
fn a_tool_left_out_cannot_be_called_directly_or_in_a_batch() {
    let url = page("<title>Before</title><p>Text</p>");
    let mut agent = agent("open,read,batch");
    text(&mut agent, "open", json!({ "url": url }));
    let refused = "tool not enabled: debug (enabled: open, read, batch)";
    assert_eq!(call(&mut agent, "debug", &json!({ "eval": "document.title='After'" })).unwrap_err(), refused);
    // Nothing runs, not even the steps before the refused one.
    let steps = json!({ "steps": [{ "tool": "open", "args": { "url": page("<title>Other</title>") } }, { "tool": "debug", "args": { "eval": "1" } }] });
    assert_eq!(call(&mut agent, "batch", &steps).unwrap_err(), format!("batch step 2: {refused}; no steps executed"));
    assert!(text(&mut agent, "open", json!({ "url": "reload" })).contains("\"Before\""));
    let steps = json!({ "steps": [{ "tool": "open", "args": { "url": url } }, { "tool": "read" }] });
    assert!(call(&mut agent, "batch", &steps).unwrap().text.contains("succeeded 2"));
    // Other spellings are not tools.
    for name in ["Debug", " debug", "debug ", "eval", ""] {
        assert!(call(&mut agent, name, &json!({ "eval": "1" })).unwrap_err().starts_with("unknown tool"), "{name:?}");
    }
    // Every tool left out, one by one.
    for tool in TOOLS.iter().filter(|tool| !["open", "read", "batch"].contains(tool)) {
        assert!(call(&mut agent, tool, &json!({})).unwrap_err().starts_with("tool not enabled: "), "{tool}");
    }
    // A script given as an address does not run in the page that is open.
    text(&mut agent, "open", json!({ "url": "javascript:void(document.title='After')" }));
    assert!(!agent.tabs.iter().any(|tab| tab.page().is_some_and(|page| page.title.contains("After"))));
}
