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
    .columns { columns: 2 } .side { writing-mode: vertical-rl } .out { position: absolute; left: 900px }
    .ib { display: inline-block } .iflex { display: inline-flex; gap: 3px } .igrid { display: inline-grid } .wrap { display: flex; flex-wrap: wrap; gap: 4px 6px } .areas { display: grid; grid-template-columns: auto minmax(40px, 1fr) min-content; gap: 5px }
    .span { grid-column: span 2; align-self: end } .minw { width: min-content } .maxw { width: max-content } .fit { width: fit-content; padding: 0 3% } .pct { width: 50%; padding: 2%; margin: 1% auto } .maxp { max-width: 70%; min-height: 30px }
    .ratio { aspect-ratio: 2; width: 60px } .shrink { flex: 0 1 200px; min-width: 0 } .basis { flex: 1 1 0 } .self { align-self: center; margin-left: auto } .sticky { position: sticky; top: 0 } .pinned { position: fixed; right: 0; bottom: 0; width: 20% }
    .fright { float: right; width: 30%; margin: 2px } .clear { clear: both } .bfc { display: flow-root } .big { font-size: 22px; line-height: 1.4 } .just { text-align: justify; text-indent: 1em } .mid2 { vertical-align: middle } .nowrap { white-space: nowrap; overflow: hidden; text-overflow: ellipsis }
    .neg { margin: -6px 0 -4px } .mb { margin: 15px 0 } .bal { text-wrap: balance } .clampy { display: -webkit-box; -webkit-box-orient: vertical; -webkit-line-clamp: 2; overflow: hidden } .cont { display: contents } .inset { position: absolute; inset: 10% 5px auto } .zoom { zoom: 1.5 } .cq { container-type: inline-size } .none { display: none } .stretch { height: 100%; min-height: 40px }";
const WORDS: [&str; 5] = ["a", "two words", "a longer run of words that wraps in a narrow place", "", "unbreakablewordofsomelength"];
const CELL: [&str; 10] = ["", "top", "mid", "low", "wide", "third", "half", "tall", "thick", "rel"];
const TABLE: [&str; 6] = ["", "collapse", "full", "fixed", "rtl", "collapse full"];
const BOX: [&str; 25] = ["", "col", "row", "grid", "fill", "grow", "h", "maxh", "all", "scroll", "center", "end", "float", "rel", "col fill", "col grow", "first", "turn", "far", "clip", "down", "columns", "side", "out", "up"];
/// Classes of a wider kind of page (every second seed).
const WIDE: [&str; 39] = ["ib", "iflex", "igrid", "wrap", "areas", "span", "minw", "maxw", "fit", "pct", "maxp", "ratio", "shrink", "basis", "self", "sticky", "pinned", "fright", "clear", "bfc", "big", "just", "mid2", "nowrap", "neg", "mb", "bal", "clampy", "cont", "inset", "zoom", "cq", "none", "stretch", "row", "col", "grid", "rel", "scroll"];

fn class(r: &mut Random, wide: bool) -> &'static str {
    if wide && r.upto(3) > 0 { r.pick(&WIDE) } else { r.pick(&BOX) }
}

fn boxes(r: &mut Random, wide: bool, depth: usize, out: &mut String) {
    for _ in 0..1 + r.upto(3) {
        out.push_str(&format!("<div class='{} {}'>{}", class(r, wide), class(r, wide), r.pick(&WORDS)));
        match r.upto(5) {
            0 | 1 if depth > 0 => boxes(r, wide, depth - 1, out),
            2 if depth > 0 => table(r, wide, depth - 1, out),
            3 => out.push_str("<b class=abs>abs</b>"),
            _ => {}
        }
        out.push_str("</div>");
    }
}

fn table(r: &mut Random, wide: bool, depth: usize, out: &mut String) {
    out.push_str(&format!("<table class='{}'>", r.pick(&TABLE)));
    for _ in 0..2 + r.upto(3) {
        out.push_str("<tr>");
        for _ in 0..2 + r.upto(2) {
            let span = ["", "", "", " colspan=2", " rowspan=2"][r.upto(5)];
            out.push_str(&format!("<td class='{}'{span}>{}", r.pick(&CELL), r.pick(&WORDS)));
            if depth > 0 && r.upto(3) == 0 {
                boxes(r, wide, depth - 1, out);
            }
            out.push_str("</td>");
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
}

#[test]
fn kept_layouts_are_those_from_scratch_under_random_changes() {
    let seeds: u64 = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(48);
    for seed in 1..=seeds {
        let mut r = Random(0x9E37_79B9_7F4A_7C15 ^ seed.wrapping_mul(0x1234_5678_9ABC));
        let mut html = format!("{}<style>{CSS}</style><body>", if seed % 4 == 0 { "" } else { "<!doctype html>" });
        let wide = seed % 2 == 0;
        table(&mut r, wide, 2, &mut html);
        boxes(&mut r, wide, 3, &mut html);
        let (engine, mut page) = load(&html);
        for step in 0..40 {
            let body = page.doc.body().unwrap();
            let all: Vec<NodeId> = page.doc.descendants(body).filter(|&n| page.doc.element(n).is_some()).collect();
            if all.is_empty() {
                break;
            }
            let el = all[r.upto(all.len())];
            let tag = page.doc.tag(el).unwrap_or("").to_string();
            let op = r.upto(6);
            match op {
                0 | 1 => {
                    let class = match tag.as_str() {
                        "td" => r.pick(&CELL).to_string(),
                        "table" => r.pick(&TABLE).to_string(),
                        "tr" => r.pick(&["", "gone", "tall"]).to_string(),
                        _ => format!("{} {}", class(&mut r, wide), class(&mut r, wide)),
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
