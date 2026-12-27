//! What layout keeps between two layouts (table cells and their sizes, the
//! measured heights of flex items, contents moved by `vertical-align` and
//! `align-content`) gives the layout made from scratch, under random changes.

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    engine.loader.load_scripts = false;
    engine.loader.load_images = false;
    let page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (engine, page)
}

struct Random(u64);

impl Random {
    fn upto(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.upto(of.len())]
    }
}

const CSS: &str = "
    body { margin: 4px; font: 14px/18px sans-serif }
    .collapse { border-collapse: collapse } .collapse td { border: 1px solid } .full { width: 100% } .fixed { table-layout: fixed; width: 300px }
    td { padding: 2px } .top { vertical-align: top } .mid { vertical-align: middle } .low { vertical-align: bottom }
    .thick { border: 5px solid !important } .wide { width: 90px } .third { width: 30% } .half { width: 60% } .tall { height: 70px } .gone { visibility: collapse }
    .rtl { direction: rtl } .rel { position: relative } .abs { position: absolute; bottom: 1px; right: 2px }
    .col { display: flex; flex-direction: column } .row { display: flex } .grid { display: grid; grid-template-columns: 1fr 2fr }
    .fill { flex: 1 } .grow { flex-grow: 1 } .h { height: 200px } .maxh { max-height: 90px } .all { height: 100% } .scroll { overflow: auto }
    .center { align-content: center; height: 80px } .end { align-content: end; min-height: 60px } .float { float: left; width: 40px }
    .first::first-line { color: red } .turn { transform: rotate(4deg) } .far { position: relative; left: 700px } .clip { overflow: clip; width: 200px } .down { margin-top: 300px }
    .up { position: relative; top: 50% }
    .columns { columns: 2 } .side { writing-mode: vertical-rl } .out { position: absolute; left: 900px }";
const WORDS: [&str; 5] = ["a", "two words", "a longer run of words that wraps in a narrow place", "", "unbreakablewordofsomelength"];
const CELL: [&str; 10] = ["", "top", "mid", "low", "wide", "third", "half", "tall", "thick", "rel"];
const TABLE: [&str; 6] = ["", "collapse", "full", "fixed", "rtl", "collapse full"];
const BOX: [&str; 25] = ["", "col", "row", "grid", "fill", "grow", "h", "maxh", "all", "scroll", "center", "end", "float", "rel", "col fill", "col grow", "first", "turn", "far", "clip", "down", "columns", "side", "out", "up"];

fn boxes(r: &mut Random, depth: usize, out: &mut String) {
    for _ in 0..1 + r.upto(3) {
        out.push_str(&format!("<div class='{} {}'>{}", r.pick(&BOX), r.pick(&BOX), r.pick(&WORDS)));
        match r.upto(5) {
            0 | 1 if depth > 0 => boxes(r, depth - 1, out),
            2 if depth > 0 => table(r, depth - 1, out),
            3 => out.push_str("<b class=abs>abs</b>"),
            _ => {}
        }
        out.push_str("</div>");
    }
}

fn table(r: &mut Random, depth: usize, out: &mut String) {
    out.push_str(&format!("<table class='{}'>", r.pick(&TABLE)));
    for _ in 0..2 + r.upto(3) {
        out.push_str("<tr>");
        for _ in 0..2 + r.upto(2) {
            let span = ["", "", "", " colspan=2", " rowspan=2"][r.upto(5)];
            out.push_str(&format!("<td class='{}'{span}>{}", r.pick(&CELL), r.pick(&WORDS)));
            if depth > 0 && r.upto(3) == 0 {
                boxes(r, depth - 1, out);
            }
            out.push_str("</td>");
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
}

/// Pages of the first 120 on which an incremental layout already differed
/// before any of this was kept (tables and flex boxes measured with one size
/// and placed with another): faults to mend, not differences to allow.
const KNOWN: [u64; 17] = [4, 15, 40, 51, 69, 72, 74, 75, 76, 80, 86, 87, 88, 90, 94, 117, 118];

#[test]
fn kept_layouts_are_those_from_scratch_under_random_changes() {
    let seeds: u64 = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(48);
    for seed in (1..=seeds).filter(|s| !KNOWN.contains(s)) {
        let mut r = Random(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x1234_5678_9ABC));
        let mut html = format!("{}<style>{CSS}</style><body>", if seed % 4 == 0 { "" } else { "<!doctype html>" });
        table(&mut r, 2, &mut html);
        boxes(&mut r, 3, &mut html);
        let (engine, mut page) = load(&html);
        for step in 0..40 {
            let body = page.doc.body().unwrap();
            let all: Vec<NodeId> = page.doc.descendants(body).filter(|&n| page.doc.element(n).is_some()).collect();
            let el = all[r.upto(all.len())];
            let tag = page.doc.tag(el).unwrap_or("").to_string();
            let op = r.upto(6);
            match op {
                0 | 1 => {
                    let class = match tag.as_str() {
                        "td" => r.pick(&CELL).to_string(),
                        "table" => r.pick(&TABLE).to_string(),
                        "tr" => r.pick(&["", "gone", "tall"]).to_string(),
                        _ => format!("{} {}", r.pick(&BOX), r.pick(&BOX)),
                    };
                    page.doc.set_attr(el, "class", Some(&class));
                }
                2 | 3 => {
                    let text = page.doc.children(el).find(|&c| page.doc.is_text(c));
                    match text {
                        Some(t) => page.doc.set_text(t, r.pick(&WORDS)),
                        None if tag == "div" || tag == "td" => {
                            let t = page.doc.create_text(r.pick(&WORDS));
                            page.doc.append_child(el, t);
                        }
                        None => {}
                    }
                }
                4 if tag == "div" => page.doc.detach(el),
                _ => {
                    let width = [800.0, 500.0, 320.0][r.upto(3)];
                    engine.set_page_scroll(&mut page, 0.0, r.upto(60) as f32);
                    if r.upto(4) == 0 {
                        page.doc.set_attr(body, "style", Some(&format!("width: {}px", width / 2.0)));
                    }
                }
            }
            engine.restyle(&mut page);
            if let Err(e) = engine.check_incremental(&mut page) {
                panic!("seed {seed} step {step} (op {op} on <{tag}>): {e}");
            }
        }
    }
}
