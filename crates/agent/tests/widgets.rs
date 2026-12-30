//! Widgets, tables, lists and waits that have to be told in full: what is
//! missing from a reply cannot be chosen. Local fixtures only.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use rabbithole_agent::{call, Agent, Config};
use serde_json::{json, Value};

fn serve(html: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 { return; }
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 { return; }
                    if line == "\r\n" || line == "\n" { break; }
                }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    url
}

fn ok(agent: &mut Agent, tool: &str, args: Value) -> String {
    call(agent, tool, &args).unwrap_or_else(|e| panic!("{tool}: {e}")).text
}

fn body(output: &str) -> &str {
    output.split_once("⟧\n").unwrap().1.rsplit_once("\n⟦/page ").unwrap().0
}

fn reference(output: &str, name: &str) -> String {
    let rest = &output[output.find(name).unwrap_or_else(|| panic!("{name}: {output}")) + name.len()..];
    let rest = &rest[rest.find('@').unwrap()..];
    rest.chars().take_while(|c| *c == '@' || c.is_ascii_alphanumeric()).collect()
}

fn agent(html: &'static str) -> Agent {
    let mut agent = Agent::new(Config { profile_dir: None, settle_cap: Duration::from_secs(3), allow_local: true, ..Config::default() });
    ok(&mut agent, "open", json!({"url": serve(html)}));
    agent
}

/// An editable combobox whose list is drawn at the end of the page, has no
/// name of its own and scrolls.
const COMBOBOX: &str = r#"<!doctype html><title>Stops</title><main><h1>Stops</h1>
<label for=stop>Stop</label><input id=stop role=combobox aria-expanded=false aria-controls=stops autocomplete=off>
<p id=picked>None</p></main>
<div class=portal><div role=listbox id=stops style="height:60px;width:300px;overflow-y:auto" hidden></div></div>
<script>
const input = document.getElementById('stop'), list = document.getElementById('stops');
let at = -1;
input.addEventListener('input', () => {
  list.replaceChildren(); at = -1;
  for (let i = 1; i <= 30; i++) {
    const name = (i % 2 ? 'North ' : 'South ') + i;
    if (!name.toLowerCase().includes(input.value.toLowerCase())) continue;
    const o = document.createElement('div');
    o.setAttribute('role', 'option'); o.id = 'o' + i; o.textContent = name; o.style.height = '20px';
    o.addEventListener('click', () => { document.getElementById('picked').textContent = 'Picked ' + name; list.hidden = true; });
    list.appendChild(o);
  }
  list.hidden = false; input.setAttribute('aria-expanded', 'true');
});
input.addEventListener('keydown', e => {
  if (e.key !== 'ArrowDown') return;
  e.preventDefault(); at++;
  input.setAttribute('aria-activedescendant', list.children[at].id);
});
</script>"#;

#[test]
fn the_options_of_a_custom_list_can_be_seen_found_and_clicked() {
    let mut agent = agent(COMBOBOX);
    let field = reference(&ok(&mut agent, "snapshot", json!({})), "combobox \"Stop\"");
    let typed = ok(&mut agent, "type", json!({"ref": field, "text": "south"}));
    assert!(typed.contains("option \"South 2\" @e") && typed.contains("option \"South 30\" @e"), "{typed}");
    let tree = ok(&mut agent, "snapshot", json!({}));
    assert!(tree.contains("listbox \"Stop\" @e"), "the list takes the name of its field: {tree}");
    assert!(tree.contains("option \"South 30\" @e"), "scrolled out of its box: {tree}");
    let found = ok(&mut agent, "find", json!({"role": "option", "name": "South 12"}));
    assert!(found.contains(" option \"South 12\""), "{found}");
    let clicked = ok(&mut agent, "click", json!({"ref": reference(&found, "⟧")}));
    assert!(clicked.contains("Picked South 12"), "{clicked}");
}

#[test]
fn the_arrow_keys_of_a_custom_list_say_where_they_are() {
    let mut agent = agent(COMBOBOX);
    let field = reference(&ok(&mut agent, "snapshot", json!({})), "combobox \"Stop\"");
    ok(&mut agent, "type", json!({"ref": field, "text": "south"}));
    ok(&mut agent, "type", json!({"ref": field, "key": "ArrowDown"}));
    let moved = ok(&mut agent, "type", json!({"ref": field, "key": "ArrowDown"}));
    assert!(moved.lines().any(|l| l.contains("option \"South 4\"") && l.ends_with(" active")), "{moved}");
    assert!(!moved.contains("no visible effect"), "{moved}");
}

#[test]
fn a_long_custom_list_is_cut_like_any_other_list() {
    let mut agent = agent(COMBOBOX);
    let field = reference(&ok(&mut agent, "snapshot", json!({})), "combobox \"Stop\"");
    ok(&mut agent, "type", json!({"ref": field, "text": "o"}));
    let small = ok(&mut agent, "snapshot", json!({"max_tokens": 120}));
    assert!(small.contains(" more items") && small.contains(", expand @e"), "{small}");
    let rest = ok(&mut agent, "snapshot", json!({"ref": reference(&small, ", expand")}));
    assert!(rest.contains("option \"South 30\" @e"), "{rest}");
}

#[test]
fn a_drop_down_button_says_its_choice_and_a_tree_its_branches() {
    let mut agent = agent(r#"<!doctype html><title>Parts</title><main><h1>Parts</h1>
        <span id=l>Size</span><button role=combobox aria-labelledby=l aria-expanded=false aria-haspopup=listbox>Medium</button>
        <ul role=tree aria-label=Files><li role=treeitem aria-expanded=true aria-label=Notes>Notes
          <ul role=group><li role=treeitem aria-label=Spring>Spring</li><li role=treeitem aria-label=Autumn>Autumn</li></ul></li></ul></main>"#);
    let tree = ok(&mut agent, "snapshot", json!({}));
    assert!(tree.contains("combobox \"Size\"") && tree.contains("value=\"Medium\""), "{tree}");
    assert!(tree.contains("treeitem \"Notes\"") && tree.contains("treeitem \"Autumn\" @e"), "{tree}");
}

const PLAN: &str = r#"<!doctype html><title>Plan</title><main><h1>Plan</h1>
<table><caption>Long sessions fill two hours</caption>
<thead><tr><th>Hour</th><th>Barn</th><th>Loft</th><th>Yard</th></tr></thead>
<tbody><tr><th>9</th><td>Baskets</td><td rowspan=2>Walls</td><td>Ropes</td></tr>
<tr><th>10</th><td>Spoons</td><td>Letters</td></tr>
<tr><th>11</th><td></td><td colspan=2>Dyes</td></tr></tbody>
<tfoot><tr><th>12</th><td>Lunch</td><td>Songs</td></tr></tfoot></table></main>"#;

#[test]
fn a_cell_that_spans_rows_or_columns_stands_in_each_of_them() {
    let mut agent = agent(PLAN);
    let tree = ok(&mut agent, "snapshot", json!({}));
    for row in ["row \"9\" | \"Baskets\" | \"Walls\" | \"Ropes\"\n", "row \"10\" | \"Spoons\" | \"↑ Walls\" | \"Letters\"\n",
                "row \"11\" | \"\" | \"Dyes\" | \"←\"\n", "row \"12\" | \"Lunch\" | \"Songs\"\n"] {
        assert!(tree.contains(row), "{row}: {tree}");
    }
    let text = ok(&mut agent, "read", json!({}));
    for row in ["| 9 | Baskets | Walls | Ropes |\n", "| 10 | Spoons | ↑ Walls | Letters |\n", "| 11 | | Dyes | ← |\n", "| 12 | Lunch | Songs |"] {
        assert!(text.contains(row), "{row}: {text}");
    }
}

#[test]
fn read_keeps_the_caption_of_a_table() {
    let text = ok(&mut agent(PLAN), "read", json!({}));
    assert!(text.contains("Long sessions fill two hours\n\n| Hour |"), "{text}");
}

#[test]
fn read_keeps_every_level_of_a_list() {
    let text = ok(&mut agent(r#"<!doctype html><title>Steps</title><main><h1>Steps</h1><ol start=3><li>Clean
        <ul><li>Mark the gaps: <ol><li>in the log</li><li>in the file <ul><li>with a comment</li></ul></li></ol></li><li>Leave the rest</li></ul></li>
        <li>Ask</li></ol></main>"#), "read", json!({}));
    assert!(text.contains("3. Clean\n  - Mark the gaps:\n    1. in the log\n    2. in the file\n      - with a comment\n  - Leave the rest\n4. Ask"), "{text}");
}

#[test]
fn read_says_how_switches_and_checkboxes_are_set() {
    let text = ok(&mut agent(r#"<!doctype html><title>Hall</title><main><h1>Hall</h1><p>Settings of the hall.</p><ul>
        <li><span id=a>Heating</span> <button role=switch aria-checked=true aria-labelledby=a disabled></button></li>
        <li><span id=b>Projector</span> <button role=switch aria-checked=false aria-labelledby=b></button></li>
        <li><label><input type=checkbox checked> Lights</label></li></ul></main>
        <style>button{width:40px;height:20px}</style>"#), "read", json!({}));
    assert!(text.contains("- Heating [x] (disabled)\n- Projector [ ]\n- [x] Lights"), "{text}");
}

#[test]
fn a_wait_for_what_is_already_there_says_that_it_did_not_wait() {
    let mut agent = agent(r#"<!doctype html><title>Count</title><main><h1>Count</h1><p>Provisional until declared.</p><p id=s>1 of 2 boxes</p>
        <button onclick="setTimeout(() => { document.getElementById('s').textContent = '2 of 2 boxes' }, 900)">Go on</button></main>"#);
    let first = ok(&mut agent, "find", json!({"text": ["declared", "elected"], "wait": 2000}));
    assert!(first.contains("Already on the page, nothing waited for; ") && first.contains("gone=true"), "{first}");
    let again = ok(&mut agent, "find", json!({"text": "declared", "wait": 2000}));
    assert!(again.ends_with("\nAlready on the page, nothing waited for."), "advice once: {again}");
    let go = reference(&ok(&mut agent, "snapshot", json!({})), "button \"Go on\"");
    let stale = ok(&mut agent, "click", json!({"ref": go, "until": "declared", "timeout": 2000}));
    assert!(stale.contains("Already on the page, nothing waited for."), "{stale}");
    let changed = ok(&mut agent, "find", json!({"text": "1 of 2 boxes", "gone": true, "wait": 3000}));
    assert!(changed.contains("Wait satisfied (gone)"), "{changed}");
}

const STANDINGS: &str = r#"<!doctype html><title>Crops</title><main><h1>Crops</h1>
<button id=b onclick="show(1)">Second field</button> <button id=c onclick="document.querySelector('#t tr:nth-child(2) td:nth-child(3)').textContent = '9'">Recount</button>
<table id=t></table></main><script>
const fields = [[['Barley', 8, 14], ['Oats', 7, 12]], [['Rye', 8, 14], ['Maize', 8, 12]]];
function show(n) {
  document.getElementById('t').innerHTML = '<tr><th>Crop</th><th>Plots</th><th>Sacks</th></tr>' + fields[n].map(([name, plots, sacks]) =>
    `<tr><td><a href="/${name}">${name}</a></td><td>${plots}</td><td>${sacks}</td></tr>`).join('');
}
show(0);
</script>"#;

#[test]
fn a_row_with_links_is_one_line() {
    let tree = ok(&mut agent(STANDINGS), "snapshot", json!({}));
    let at = tree.find("row \"Crop\" | \"Plots\" | \"Sacks\"\n").unwrap_or_else(|| panic!("{tree}"));
    let rows: Vec<&str> = tree[at..].lines().skip(1).take(2).map(str::trim).collect();
    assert!(rows[0].starts_with("row link \"Barley\" @e") && rows[0].ends_with(" | \"8\" | \"14\""), "{tree}");
    assert!(rows[1].starts_with("row link \"Oats\" @e") && rows[1].ends_with(" | \"7\" | \"12\""), "{tree}");
}

#[test]
fn a_table_that_was_replaced_is_told_row_by_row_with_every_number() {
    let mut agent = agent(STANDINGS);
    let button = reference(&ok(&mut agent, "snapshot", json!({})), "button \"Second field\"");
    let reply = ok(&mut agent, "click", json!({"ref": button}));
    // 8, 12 and 14 were on the page before too.
    for (name, rest) in [("Rye", " | \"8\" | \"14\""), ("Maize", " | \"8\" | \"12\"")] {
        assert!(reply.lines().any(|l| l.starts_with(&format!("+ row link \"{name}\" @e")) && l.ends_with(rest)), "{name}: {reply}");
        assert!(!reply.contains(&format!("+ link \"{name}\"")), "said twice: {reply}");
    }
    assert!(!reply.contains("- link \"Barley\"") && reply.contains("- row link \"Barley\""), "{reply}");
}

#[test]
fn a_cell_that_changes_shows_its_row_and_what_it_was() {
    let mut agent = agent(STANDINGS);
    let button = reference(&ok(&mut agent, "snapshot", json!({})), "button \"Recount\"");
    let reply = ok(&mut agent, "click", json!({"ref": button}));
    assert!(reply.lines().any(|l| l.starts_with("~ row link \"Barley\" @e") && l.ends_with(" | \"8\" | \"9\" (was \"14\")")), "{reply}");
}

#[test]
fn the_controls_of_a_row_keep_their_state_and_a_layout_table_is_not_a_row() {
    let mut agent = agent(r#"<!doctype html><title>Tables</title><main><h1>Tables</h1>
        <table><tr><td>Rye</td><td><input type=checkbox aria-label="Take Rye"></td></tr></table>
        <table><tr><td><a href=/1>One</a><br><a href=/2>Two</a><br><a href=/3>Three</a><br><a href=/4>Four</a><br><a href=/5>Five</a><br><a href=/6>Six</a><br><a href=/7>Seven</a></td>
        <td><h2>Welcome</h2><p>Text of the page.</p></td></tr></table></main>"#);
    let tree = ok(&mut agent, "snapshot", json!({}));
    assert!(tree.lines().any(|l| l.trim().starts_with("row \"Rye\" | checkbox \"Take Rye\" @e") && l.ends_with(" unchecked")), "{tree}");
    assert!(tree.contains("heading(2) \"Welcome\"") && tree.matches("row ").count() == 1, "{tree}");
    let clicked = ok(&mut agent, "click", json!({"ref": reference(&tree, "checkbox \"Take Rye\"")}));
    assert!(clicked.contains("checkbox \"Take Rye\" @e") && clicked.contains(" checked"), "{clicked}");
}
