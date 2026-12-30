//! Main-content selection through the real tool dispatcher; local fixtures only.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use rabbithole_agent::{ax, call, read, refs::RefMap, summary, Agent, Config};
use rabbithole_engine::{net::Url, Engine, Page, Viewport};
use serde_json::{json, Value};

const DYNAMIC: &str = include_str!("fixtures/reading-dynamic-cards.html");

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

fn load_page(html: &str) -> Page {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    engine.load_html(html, Url::parse_absolute("https://reader.example.test/").unwrap(), Viewport { width: 1000.0, height: 800.0 })
}

fn overview(page: &Page) -> String {
    let mut refs = RefMap::default();
    let tree = ax::build(&[ax::FrameView { page, children: vec![] }], &mut refs, &ax::BuildOptions::default()).0;
    summary::render(page, &tree, &mut refs, &[]).join("\n")
}

#[test]
fn read_dynamic_inline_cards_keeps_document_write_load_and_later_append() {
    let url = serve(DYNAMIC);
    let mut agent = Agent::new(Config { profile_dir: None, settle_cap: Duration::from_secs(3), allow_local: true, ..Config::default() });
    let opened = ok(&mut agent, "open", json!({"url": url}));
    assert!(opened.contains("chars in main (read shows it)"), "{opened}");
    assert!(opened.chars().count() < 900, "{opened}");
    assert!(!opened.contains("Loaded saying 2:"), "summary must not dump the article: {opened}");
    let plain = ok(&mut agent, "read", json!({"links": false}));
    let text = body(&plain);
    assert_eq!(text.matches("saying ").count(), 10, "{plain}");
    assert!(text.contains("Written saying 1:") && text.contains("Loaded saying 10:") && text.contains("pingüino 🐇"), "{plain}");
    assert!(!text.contains("Footer-only") && !text.contains("Navigation only") && !text.contains("Add another saying"), "{plain}");
    assert!(!text.contains("@e"), "{plain}");

    let linked = ok(&mut agent, "read", json!({}));
    let writer = reference(&linked, "[Writer 1]");
    assert!(body(&linked).contains("[Writer 1](@e"), "{linked}");
    let scoped = ok(&mut agent, "read", json!({"ref": writer, "links": false}));
    assert_eq!(body(&scoped), "Writer 1", "{scoped}");
    let limited = ok(&mut agent, "read", json!({"links": false, "max_tokens": 100}));
    assert_eq!(body(&limited), text.chars().take(400).collect::<String>());
    assert!(limited.contains("continues: read links=false offset=400 max_tokens="), "{limited}");
    let continued = ok(&mut agent, "read", json!({"links": false, "offset": 400, "max_tokens": 100}));
    assert_eq!(body(&continued), text.chars().skip(400).take(400).collect::<String>());

    let snapshot = ok(&mut agent, "snapshot", json!({}));
    let more = reference(&snapshot, "button \"Add another saying\"");
    ok(&mut agent, "click", json!({"ref": more}));
    let changed = ok(&mut agent, "read", json!({"links": false}));
    assert!(body(&changed).contains("Loaded saying 11:"), "{changed}");
    assert_eq!(body(&changed).matches("saying ").count(), 11, "{changed}");
}

#[test]
fn read_main_and_article_markers_preserve_prose_and_citation_options() {
    let prose = "A substantive article explains its subject with complete sentences, enough context, and useful details for a careful reader. ".repeat(6);
    let page = load_page(&format!("<!doctype html><nav><p>Navigation noise</p></nav><main><article><h1>Article</h1><p>{prose}<a href='/guide'>guide</a><sup><a href='#note'>[1]</a></sup></p></article></main><footer><p>Footer noise</p></footer>"));
    let selected = read::main_content(&page).unwrap();
    assert!(page.doc.is_element(selected, "article"));
    let plain = read::read_with_options(&page, &mut RefMap::default(), 0, false, false);
    assert!(plain.contains(&prose) && plain.contains("guide"), "{plain}");
    assert!(!plain.contains("Navigation noise") && !plain.contains("Footer noise") && !plain.contains("[1]"), "{plain}");
    let cited = read::read_with_options(&page, &mut RefMap::default(), 0, true, true);
    assert!(cited.contains("[guide](@e") && cited.contains("[[1]](@e"), "{cited}");
}

#[test]
fn read_falls_back_to_filtered_body_when_no_prose_container_is_clear() {
    let page = load_page("<!doctype html><nav><p>Not the content, despite a paragraph long enough to attract a score.</p></nav><span>First independent fragment.</span><span>Second independent fragment.</span><footer><p>Not the content either, with a tempting paragraph and <a href='/'>a link</a>.</p></footer>");
    assert_eq!(read::main_content(&page), page.doc.body());
    let text = read::read_with_options(&page, &mut RefMap::default(), 0, false, false);
    assert!(text.contains("First independent fragment.") && text.contains("Second independent fragment."), "{text}");
    assert!(!text.contains("Not the content"), "{text}");
}

#[test]
fn read_small_semantic_main_does_not_displace_substantial_prose_outside() {
    let shell = "An introduction which does not contain the actual collection. ".repeat(5);
    let story = "The actual collection remains outside the shell, with enough detail to identify the page's substantial prose. ".repeat(10);
    let page = load_page(&format!("<!doctype html><main><p>{shell}</p><button>Open collection</button></main><article><p>{story}</p></article><footer><p>Footer information, not the collection.</p></footer>"));
    let text = read::read_with_options(&page, &mut RefMap::default(), 0, false, false);
    assert!(text.contains(story.trim()), "{text}");
    assert!(!text.contains("Footer information") && !text.contains("Open collection"), "{text}");
}

#[test]
fn summary_sparse_outline_counts_unicode_prose_without_markup_or_hidden_text() {
    let prose = "é🐇".repeat(110);
    let hidden = "INVISIBLE".repeat(2000);
    let page = load_page(&format!("<!doctype html><main><p>{prose}</p><p hidden>{hidden}</p><script>{hidden}</script><form><label>Secret form label<input value='hidden-value'></label></form></main><footer>{hidden}</footer>"));
    let summary = overview(&page);
    assert!(summary.contains("text: 220 chars in main (read shows it)"), "{summary}");
    assert!(!summary.contains("INVISIBLE") && !summary.contains("hidden-value"), "{summary}");
    let short = overview(&load_page("<!doctype html><main><p>A short introduction.</p></main>"));
    assert!(!short.contains("chars in main"), "{short}");
}

#[test]
fn read_and_summary_omit_an_invisible_body_without_changing_explicit_ref_scope() {
    let direct = "Direct body prose 🐇 ".repeat(20);
    for attributes in ["style='display:none'", "aria-hidden='true'"] {
        let page = load_page(&format!("<!doctype html><body {attributes}>{direct}<div>Nested body prose.</div></body>"));
        let summary = overview(&page);
        assert!(!summary.contains("chars in main"), "{attributes}: {summary}");
        let read = read::read_with_options(&page, &mut RefMap::default(), 0, false, false);
        assert!(read.is_empty(), "{attributes}: {read}");
        // Explicit ref remains the requested subtree, rather than selecting a
        // different main or changing the established root-node conversion.
        let scoped = read::read_subtree_with_options(&page, &mut RefMap::default(), 0, page.doc.body().unwrap(), false, false);
        assert!(scoped.contains("Direct body prose 🐇"), "{attributes}: {scoped}");
    }
    let page = load_page(&format!("<!doctype html><body>{direct}</body>"));
    assert!(overview(&page).contains("chars in main (read shows it)"));
    assert!(read::read_with_options(&page, &mut RefMap::default(), 0, false, false).contains("Direct body prose 🐇"));
    let positioned = load_page(&format!("<!doctype html><body style='margin:0;height:0'><div style='position:absolute;top:20px;left:20px;width:400px'>{direct}</div></body>"));
    assert!(overview(&positioned).contains("chars in main (read shows it)"));
    assert!(read::read_with_options(&positioned, &mut RefMap::default(), 0, false, false).contains("Direct body prose 🐇"));
}

#[test]
fn read_and_summary_preserve_visible_descendants_of_a_visibility_hidden_root() {
    let prose = "é🐇".repeat(110);
    let hidden = "Hidden direct text. ".repeat(100);
    let page = load_page(&format!("<!doctype html><body style='visibility:hidden'>{hidden}<div style='visibility:visible'>{prose}</div></body>"));
    let summary = overview(&page);
    assert!(summary.contains("text: 220 chars in main (read shows it)"), "{summary}");
    let text = read::read_with_options(&page, &mut RefMap::default(), 0, false, false);
    assert!(text.contains(&prose) && !text.contains("Hidden direct text"), "{text}");

    let page = load_page(&format!("<!doctype html><html style='visibility:hidden'><body style='visibility:visible'>{prose}</body></html>"));
    let summary = overview(&page);
    assert!(summary.contains("text: 220 chars in main (read shows it)"), "{summary}");
    assert!(read::read_with_options(&page, &mut RefMap::default(), 0, false, false).contains(&prose));
}

/// Sixty days of notes with a correction in the middle: about 26,000 characters.
fn journal() -> &'static str {
    let mut html = String::from("<!doctype html><title>Field journal</title><main><article><h1>Field journal</h1><p>The draft proposed Ash Pier.</p>");
    for day in 1..=60 {
        if day == 40 { html.push_str("<div class=head><h2>Final correction</h2><span>[edit]</span></div><p>The station is <b>Reed Bank</b>. The team accepted 217 samples.</p><h3>Method</h3><p>Counted twice.</p>"); }
        html.push_str(&format!("<h2>Day {day}</h2><p>{}</p>", "The crew moved the lower gauge inland and kept both readings in the log. ".repeat(5)));
    }
    html.push_str("<h2>Appendix</h2><p>Correction exception: freezing fog.</p></article></main>");
    Box::leak(html.into_boxed_str())
}

fn journal_agent() -> Agent {
    let url = serve(journal());
    let mut agent = Agent::new(Config { profile_dir: None, settle_cap: Duration::from_secs(3), allow_local: true, ..Config::default() });
    let opened = ok(&mut agent, "open", json!({"url": url}));
    assert!(opened.contains(" chars in main (read max_tokens="), "a long text says how to read all of it: {opened}");
    agent
}

fn argument(text: &str, key: &str) -> usize {
    text.split(&format!("{key}=")).nth(1).unwrap_or_else(|| panic!("{key}: {text}")).chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap()
}

#[test]
fn a_long_article_is_read_in_two_calls_or_in_the_one_the_summary_gives() {
    let mut agent = journal_agent();
    let first = ok(&mut agent, "read", json!({}));
    let note = first.lines().last().unwrap().to_string();
    let offset = argument(&note, "offset");
    // The rest fits the default budget, so none is suggested.
    assert!(offset == 16_000 && !note.contains("max_tokens"), "{note}");
    let second = ok(&mut agent, "read", json!({"offset": offset}));
    assert!(!second.contains("(continues:") && body(&second).ends_with("freezing fog."), "{note}");
    let total = body(&first).chars().count() + body(&second).chars().count();
    assert!(note.contains(&format!("; {} chars left)", total - offset)), "{note}");
    assert!(first.lines().next().unwrap().ends_with(&format!("({total} chars)")), "{first}");
    assert!(second.lines().next().unwrap().ends_with(&format!("(16000–{total} of {total} chars)")), "{second}");

    let ti = agent.active.unwrap();
    let budget = argument(&agent.summary_text(ti).unwrap(), "max_tokens");
    let whole = ok(&mut agent, "read", json!({"max_tokens": budget}));
    assert_eq!(body(&whole), format!("{}{}", body(&first), body(&second)));
    assert!(!whole.contains("(continues:"));

    // With a small budget the note gives the one that returns the rest.
    let start = ok(&mut agent, "read", json!({"max_tokens": 1000}));
    let rest = ok(&mut agent, "read", json!({"offset": 4000, "max_tokens": argument(start.lines().last().unwrap(), "max_tokens")}));
    assert_eq!(body(&whole), format!("{}{}", body(&start), body(&rest)));

    let past = ok(&mut agent, "read", json!({"offset": 90_000}));
    assert!(past.contains(&format!("(offset=90000 is past the end of the {total} chars)")), "{past}");
}

#[test]
fn a_cut_read_repeats_the_arguments_its_offset_depends_on() {
    let mut agent = journal_agent();
    let found = ok(&mut agent, "find", json!({"text": "Field journal"}));
    let title = reference(&found, "");
    let cut = ok(&mut agent, "read", json!({"ref": title, "links": false, "max_tokens": 100}));
    assert!(cut.contains(&format!("(continues: read ref={title} links=false offset=400")), "{cut}");
}

#[test]
fn a_heading_brings_its_section_in_find_and_read() {
    let mut agent = journal_agent();
    let found = ok(&mut agent, "find", json!({"text": "Final correction"}));
    assert!(found.contains("heading \"Final correction\"") && found.contains("section: \"[edit] The station is Reed Bank. The team accepted 217 samples.\""), "{found}");
    let r = reference(&found, "");
    let section = ok(&mut agent, "read", json!({"ref": r}));
    assert_eq!(body(&section), "## Final correction\n\n[edit]\n\nThe station is **Reed Bank**. The team accepted 217 samples.\n\n### Method\n\nCounted twice.");
    // A paragraph that is a result of its own is not said twice.
    let both = ok(&mut agent, "find", json!({"text": ["Appendix", "freezing fog"]}));
    assert_eq!(both.matches("freezing fog.").count(), 1, "{both}");
    let day = ok(&mut agent, "find", json!({"text": "Day 41", "window": 60}));
    assert!(day.contains("section: \"The crew moved the lower gauge inland") && day.contains("…\""), "{day}");
    // window=0 is the plain result, and many headings share three windows.
    assert!(!ok(&mut agent, "find", json!({"text": "Final correction", "window": 0})).contains("section:"));
    let days = ok(&mut agent, "find", json!({"text": "Day", "window": 100}));
    assert!((1..=4).contains(&days.matches("section: ").count()), "{days}");
}

#[test]
fn a_scroll_that_stops_short_says_where_the_target_is() {
    let mut agent = journal_agent();
    let short = ok(&mut agent, "scroll", json!({"until": "Counted twice", "max_steps": 2}));
    assert!(short.contains("Counted twice is still not visible: it is further down; scroll ref=@e"), "{short}");
    assert!(!short.contains("changed visually"), "{short}");
    let r = reference(&short, "scroll ref=");
    ok(&mut agent, "scroll", json!({"ref": r}));
    let there = ok(&mut agent, "scroll", json!({"until": "Counted twice"}));
    assert!(there.contains("is visible (1 steps)"), "{there}");
    let absent = ok(&mut agent, "scroll", json!({"until": "No such words", "max_steps": 1}));
    assert!(absent.contains("it is not in the visible text of the page"), "{absent}");
}

#[test]
fn a_snapshot_says_how_many_texts_it_shortened() {
    let mut agent = journal_agent();
    let snapshot = ok(&mut agent, "snapshot", json!({}));
    let shortened = snapshot.matches("…\"").count();
    assert!(shortened > 0 && snapshot.contains(&format!("{shortened} text(s) shortened (…)")), "{snapshot}");
}

#[test]
fn a_long_table_is_read_with_all_its_rows() {
    let rows: String = (1..=90).map(|i| format!("<tr><td>Row {i}</td><td>{i}</td></tr>")).collect();
    let page = load_page(&format!("<!doctype html><main><h1>Rows</h1><table>{rows}</table></main>"));
    let text = read::read(&page, &mut RefMap::default(), 0);
    assert!(text.contains("| Row 61 | 61 |") && text.ends_with("| Row 90 | 90 |"), "{text}");
}

/// The number a page prints in its last record is not how many it shows.
#[test]
fn a_page_of_records_says_how_many_articles_it_shows() {
    let records: String = (11..=20).map(|i| format!("<article><b>{i}</b><p>Sketch {i} starts with rain.</p><article>A reply</article></article>")).collect();
    let html: &'static str = Box::leak(format!("<!doctype html><title>Sayings</title><main><h1>Sayings</h1><div>{records}</div><article hidden>Draft</article></main>").into_boxed_str());
    let url = serve(html);
    let mut agent = Agent::new(Config { profile_dir: None, settle_cap: Duration::from_secs(3), allow_local: true, ..Config::default() });
    let opened = ok(&mut agent, "open", json!({"url": url}));
    assert!(opened.lines().any(|l| l.starts_with("main @e") && l.contains("10 articles, no controls")), "{opened}");
    let snapshot = ok(&mut agent, "snapshot", json!({}));
    assert!(snapshot.lines().any(|l| l.starts_with("[main] @e") && l.ends_with(" 10 articles")), "{snapshot}");
    let text = ok(&mut agent, "read", json!({}));
    assert!(text.lines().next().unwrap().ends_with(" chars, 10 articles)"), "{text}");
    // One article is the page itself.
    let page = load_page("<!doctype html><main><article><p>One.</p></article></main>");
    assert_eq!(read::articles(&page, None), 1);
    assert!(!overview(&page).contains("articles"));
}

#[test]
fn a_summary_states_equal_counts_once() {
    let same = overview(&load_page("<!doctype html><main><h1>One</h1><a href=/a>A</a></main>"));
    assert!(same.contains(" = whole page: 1 links") && !same.contains("; whole page"), "{same}");
    let more = overview(&load_page("<!doctype html><nav><a href=/n>N</a></nav><main><h1>One</h1><a href=/a>A</a></main>"));
    assert!(more.contains(": 1 links; whole page: 2 links"), "{more}");
}

#[test]
fn a_summary_lists_the_landmarks_unless_main_is_the_only_one() {
    let main = overview(&load_page("<!doctype html><main><h1>One</h1></main>"));
    assert!(!main.contains("landmarks:") && main.contains("main @e"), "{main}");
    for page in ["<!doctype html><nav><a href=/n>N</a></nav><main><h1>One</h1></main>", "<!doctype html><main aria-label=Results><h1>One</h1></main>"] {
        let text = overview(&load_page(page));
        assert!(text.contains("landmarks:") && text.contains("[main"), "{text}");
    }
}
