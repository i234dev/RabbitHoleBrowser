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
    let limit = std::env::var("RH_FUZZ_SEEDS").ok().and_then(|v| v.parse::<u64>().ok());
    // Keep the original sequences alongside the small reductions. An
    // explicit limit still means exactly the requested prefix.
    let regressions: &[u64] = if limit.is_none() { &[503, 611, 1192] } else { &[] };
    for seed in (1..=limit.unwrap_or(48)).chain(regressions.iter().copied()) {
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

/// The smallest pages found for each fault the random test showed. The
/// elements to change are marked `data-t0`, `data-t1`...
#[test]
fn small_pages_that_once_differed_from_a_full_layout() {
    enum Change {
        Class(&'static str),
        Body(&'static str),
        Text(&'static str),
        Detach,
        Scroll(f32),
    }
    use Change::*;
    const LONG: &str = "a longer run of words that wraps in a narrow place";
    let cases: [(&str, &str, &[Change]); 9] = [
        ("collapsed borders of a flex item", "<body><div class=row><table class=collapse data-t0><tr><td>a", &[Body("overflow: auto")]),
        ("offset of a grid item in its container's baseline",
            "<body style='width: 400px'><table><tr><td><div><div data-t0></div><div class=igrid><b class=up>a</b></div></div></table>", &[Text("two words")]),
        ("a box hidden by a line clamp",
            "<body><table><tr><td><div data-t0>a</div></table><div class=clampy>LONG<div class=ib>a</div></div>", &[Body("width: 160px")]),
        ("an absolute box after a line clamp",
            "<body><table data-t0></table><div><div class='clampy big'><div class=cont>LONG</div><div class=out></div></div></div>", &[Body("width: 250px")]),
        ("a percentage offset in a cell with another height",
            "<body style='width: 400px'><table class=collapse><tr><td rowspan=2><td rowspan=2><tr><td><td class=tall colspan=2><div class='up ib'></div><div><table><tr><td></table></div><tr><td colspan=2><td><td class=thick data-t0></table>",
            &[Class("rel")]),
        ("an empty box moved to the next column",
            "<body style='width: 400px'><table><tr><td rowspan=2 data-t0></table><div class=columns><table><tr><td>LONG<td class=third rowspan=2><tr><td rowspan=2><td rowspan=2>unbreakablewordofsomelength<div class=center><div>LONG</div><div class=grid>LONG</div><div></div></div></table></div>",
            &[Body("width: 160px")]),
        ("an absolute box laid out again inside kept ones",
            "<body><table><tr><td rowspan=2><div class=cq></div></table><div class=col data-t0><div class=out><div class=cont><div class=up></div></div><div class=side><div>a</div></div></div></div>", &[Scroll(55.0)]),
        ("the cells of a row moved",
            "<body><div class=row><div><div><table><tr><td colspan=2 data-t2><td class=tall></table></div><div data-t1>a</div></div><div class=cont><table><tr data-t0><td rowspan=2>a</table></div></div>",
            &[Class("gone"), Detach, Text(LONG)]),
        ("borders around a collapsed row",
            "<body style='width: 400px'><table><tr><td><div class='pct mb'></div><tr><td colspan=2><div><div class=mb>a</div><div class=center data-t0></div></div></table><div><table class=collapse><tr><td><tr class=gone><tr><td>LONG<td>LONG<td>two words<tr><td><td class=thick colspan=2>unbreakablewordofsomelength</table></div>",
            &[Class("out inset")]),
    ];
    for (what, body, changes) in cases {
        for doctype in ["", "<!doctype html>"] {
            let (engine, mut page) = load(&format!("{doctype}<style>{CSS}</style>{}", body.replace("LONG", LONG)));
            let root = page.doc.body().unwrap();
            for (i, change) in changes.iter().enumerate() {
                let el = page.doc.descendants(root).find(|&n| page.doc.attr(n, &format!("data-t{i}")).is_some()).unwrap();
                match change {
                    Class(c) => page.doc.set_attr(el, "class", Some(c)),
                    Body(s) => page.doc.set_attr(root, "style", Some(s)),
                    Text(t) => {
                        let t = page.doc.create_text(t);
                        page.doc.append_child(el, t);
                    }
                    Detach => page.doc.detach(el),
                    Scroll(y) => engine.set_page_scroll(&mut page, 0.0, *y),
                }
                engine.restyle(&mut page);
                if let Err(e) = engine.check_incremental(&mut page) {
                    panic!("{what} (change {i}, {}): {e}", if doctype.is_empty() { "quirks" } else { "standards" });
                }
            }
        }
    }
}

// Reduced from seed 1192. The table moves a paragraph of ten 30.8px
// lines. Summing from its new page position used to give 619.4999px
// where moving the kept paragraph gave 619.5px.
#[test]
fn fractional_lines_keep_their_height_when_a_table_moves_them() {
    for doctype in ["", "<!doctype html>"] {
        for (prefix, clearance) in [
            ("", 0.0),
            ("<span style='float:right;width:10px;height:40px'></span>x<br style='clear:both'>", 40.0),
        ] {
            let (engine, mut page) = load(&format!("{doctype}<style>
                body {{ margin:0 }} table {{ border-spacing:0 }} td {{ padding:0 }}
                #text {{ font-size:22px; line-height:1.4 }}
                </style><table><tr><td id=cell>x</td></tr></table>\
                <div id=text>{prefix}a<br>b<br>c<br>d<br>e<br>f<br>g<br>h<br>i<br>j</div>"));
            let cell = page.doc.element_by_id("cell").unwrap();
            let text = page.doc.element_by_id("text").unwrap();
            for top in [311.5_f32, 1024., 311.5] {
                page.doc.set_attr(cell, "style", Some(&format!("height:{top}px")));
                engine.restyle(&mut page);
                engine.check_incremental(&mut page).unwrap();
                let rect = page.rect_of(text).unwrap();
                assert_eq!((rect.y, rect.h), (top, clearance + 308.));
                assert_eq!(page.content_height(), top + clearance + 308.);
            }
        }
    }
}

#[test]
fn kept_items_move_their_contents_when_their_height_becomes_definite() {
    let (engine, mut page) = load("<!doctype html><body><div id=c style='display:flex;align-items:start'><div><p id=t style='margin:0;height:20px;position:relative;top:50%'>x</p></div></div>");
    let id = |page: &Page, id| page.doc.element_by_id(id).unwrap();
    let mut tops = Vec::new();
    for align in ["start", "stretch", "center", "normal"] {
        let c = id(&page, "c");
        page.doc.set_attr(c, "style", Some(&format!("display:flex;align-items:{align}")));
        engine.restyle(&mut page);
        engine.check_incremental(&mut page).unwrap();
        let t = id(&page, "t");
        tops.push(page.rect_of(t).unwrap().y - page.rect_of(c).unwrap().y);
    }
    assert_eq!(tops, [0.0, 10.0, 0.0, 10.0]);
}
