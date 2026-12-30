//! Which elements a child list change restyles through sibling-dependent
//! selectors (`:first-child`, `:nth-*`, `*-of-type`, `+`, `~`, inside `:not()`,
//! `:is()` and `:has()`): enough, compared with a full restyle over random
//! sequences of DOM changes, and few, on pages with such rules.

use rabbithole_engine::dom::NodeId;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    engine.loader.load_scripts = false;
    engine.loader.load_images = false;
    engine.loader.load_fonts = false;
    let url = Url::parse("https://example.test/").unwrap();
    let page = engine.load_html(html, url, Viewport { width: 800.0, height: 600.0 });
    (engine, page)
}

/// xorshift64*
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }

    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const TAGS: [&str; 4] = ["div", "p", "span", "section"];
const CLASSES: [&str; 4] = ["a", "b", "c", "d"];

fn simple(r: &mut Rng) -> String {
    match r.below(7) {
        0 => "*".into(),
        1 | 2 => r.pick(&TAGS).to_string(),
        3 => format!("{}.{}", r.pick(&TAGS), r.pick(&CLASSES)),
        4 => format!("#i{}", r.below(8)),
        _ => format!(".{}", r.pick(&CLASSES)),
    }
}

fn structural(r: &mut Rng) -> String {
    let s = [
        ":first-child", ":last-child", ":only-child", ":nth-child(odd)", ":nth-child(3)", ":nth-last-child(2)", ":nth-last-child(even)",
        ":first-of-type", ":last-of-type", ":only-of-type", ":nth-of-type(2)", ":nth-last-of-type(2)", ":empty",
        ":nth-child(2 of .a)", ":nth-last-child(1 of .b)",
    ];
    r.pick(&s).to_string()
}

fn compound(r: &mut Rng, depth: usize) -> String {
    let base = simple(r);
    match r.below(9) {
        0 | 1 => base,
        2..=4 => format!("{base}{}", structural(r)),
        5 => format!("{base}:not({})", structural(r)),
        6 if depth < 2 => format!("{base}:is({}, {})", complex(r, depth + 1), structural(r)),
        7 if depth < 2 => format!("{base}:not({})", complex(r, depth + 1)),
        8 if depth == 0 => {
            let comb = r.pick(&["", "> ", "+ ", "~ "]).to_string();
            format!("{base}:has({comb}{})", complex(r, 1))
        }
        _ => format!("{base}{}", structural(r)),
    }
}

fn complex(r: &mut Rng, depth: usize) -> String {
    let mut s = compound(r, depth);
    for _ in 0..r.below(3) {
        s.push_str(r.pick(&[" ", " > ", " + ", " ~ ", " + ", " ~ "]));
        s.push_str(&compound(r, depth));
    }
    s
}

fn sheet(r: &mut Rng) -> String {
    let props = ["color: rgb(1, 2, 3)", "margin-left: 7px", "--v: 1", "display: none", "padding-top: 3px", "font-size: 21px", "text-indent: 4px"];
    let mut css = String::new();
    for i in 0..3 + r.below(5) {
        let pseudo = match r.below(12) {
            0 => "::before",
            1 => "::first-line",
            _ => "",
        };
        // (Distinct values, so that a rule missing or in excess shows.)
        let prop = r.pick(&props).replace("rgb(1", &format!("rgb({}", 10 + i)).replace("7px", &format!("{}px", 7 + i));
        css.push_str(&format!("{}{pseudo} {{ {prop} }}\n", complex(r, 0)));
    }
    css
}

/// Selectors with compounds that name nothing (`.a > :last-child .b`, `.a :has(.b) *`), also in nested rules.
fn unnamed_sheet(r: &mut Rng) -> String {
    fn unnamed(r: &mut Rng) -> String {
        match r.below(8) {
            0 => "*".into(),
            6 => format!(":is({} {} {})", structural(r), r.pick(&["~", "+"]), simple(r)),
            7 => format!(":is(:has({} {}) {} {})", r.pick(&["~", "+", ">"]), simple(r), r.pick(&["~", "+"]), simple(r)),
            1 => format!(":not({})", structural(r)),
            2 => format!("{}{}", r.pick(&TAGS), structural(r)),
            3 => format!("{}:has({}{})", r.pick(&["", "", ":root", ".a.b"]), r.pick(&["", "> ", "+ ", "~ "]), compound(r, 1)),
            4 => format!(":not(:has({}{}))", r.pick(&["", "> ", "+ ", "~ "]), compound(r, 1)),
            _ => structural(r),
        }
    }
    let props = ["color: rgb(1, 2, 3)", "margin-left: 7px", "--v: 1", "padding-top: 3px", "text-indent: 4px"];
    let mut css = String::new();
    for i in 0..3 + r.below(5) {
        let prop = r.pick(&props).replace("rgb(1", &format!("rgb({}", 10 + i)).replace("7px", &format!("{}px", 7 + i));
        let mut s = String::new();
        for _ in 0..1 + r.below(3) {
            let left = match r.below(6) {
                0 => format!(":is({})", simple(r)),
                1 => format!(".{}.{}", r.pick(&CLASSES), r.pick(&CLASSES)),
                _ => compound(r, 1),
            };
            s.push_str(&format!("{left}{}{}{}", r.pick(&[" ", " > ", " > ", " + ", " ~ "]), unnamed(r), r.pick(&[" ", " > ", " + "])));
        }
        s.push_str(&if r.below(2) == 0 { "*".to_string() } else { simple(r) });
        css.push_str(&match r.below(4) {
            0 => format!("{} {{ {}{} {{ {prop} }} }}\n", complex(r, 1), r.pick(&["> ", "& ", "+ "]), s),
            _ => format!("{s} {{ {prop} }}\n"),
        });
    }
    css
}

/// Compounds of several names, an attribute among them, and what they ask of a child: `.a.b[data-x] > p.c`.
fn names_sheet(r: &mut Rng) -> String {
    let names = |r: &mut Rng| {
        let mut s = if r.below(4) == 0 { r.pick(&TAGS).to_string() } else { String::new() };
        for _ in 0..1 + r.below(2) {
            s.push_str(&format!(".{}", r.pick(&CLASSES)));
        }
        s.push_str(r.pick(&["", "", "[data-x]", "[data-x=\"1\"]", "[data-x^=\"1\"]", ":not([data-x])"]));
        s
    };
    let mut css = "[data-x=never] { color: red }\n".to_string();
    for i in 0..4 + r.below(5) {
        let mut s = String::new();
        for _ in 0..1 + r.below(3) {
            let part = match r.below(6) {
                0 => format!("{}{}", r.pick(&TAGS), structural(r)),
                1 => format!("{}{}", names(r), structural(r)),
                2 => format!("{}:is({}, {} > {})", r.pick(&TAGS), structural(r), names(r), structural(r)),
                3 => format!(":is({}, {})", names(r), names(r)),
                _ => names(r),
            };
            s.push_str(&format!("{part}{}", r.pick(&[" ", " > ", " > ", " > ", " + ", " ~ "])));
        }
        s.push_str(&if r.below(3) == 0 { "*".to_string() } else { simple(r) });
        css.push_str(&format!("{s} {{ {}: {}px }}\n", r.pick(&["margin-left", "padding-top", "text-indent"]), 3 + i));
    }
    css
}

/// Another set of classes or another `data-x`, or both at once.
fn rename(r: &mut Rng, page: &mut Page) -> String {
    let all = places(page);
    let e = *r.pick(&all);
    let what = r.below(4);
    let mut done = String::new();
    if what != 0 {
        let class = format!("{} {}", r.pick(&CLASSES), r.pick(&["", "a", "b", "c", "d"]));
        page.doc.set_attr(e, "class", Some(&class));
        done.push_str(&format!("class {class} on {e} "));
    }
    if what != 1 {
        let x = *r.pick(&[None, Some("1"), Some("12"), Some("2")]);
        page.doc.set_attr(e, "data-x", x);
        done.push_str(&format!("data-x {x:?} on {e}"));
    }
    done
}

/// A sheet about controls, whose state other controls of the form decide.
fn form_sheet(r: &mut Rng) -> String {
    let states = [":default", ":indeterminate", ":valid", ":invalid", ":checked", ":disabled", ":enabled", ":required", ":placeholder-shown"];
    let mut css = String::new();
    for i in 0..4 + r.below(5) {
        let state = r.pick(&states).to_string();
        let tag = r.pick(&["", "input", "button", "form", "fieldset", "select", "option", ".a", ".b"]).to_string();
        let selector = match r.below(6) {
            0 => format!("{tag}{state} + {}", simple(r)),
            1 => format!("{tag}{state} {}", simple(r)),
            2 => format!("{}:has({tag}{state})", simple(r)),
            3 => format!("{tag}:not({state})"),
            4 => format!("{tag}{state} ~ {}{}", simple(r), structural(r)),
            _ => format!("{tag}{state}"),
        };
        css.push_str(&format!("{selector} {{ {} }}\n", r.pick(&["color: rgb(1, 2, 3)", "margin-left: 7px", "padding-top: 3px", "text-indent: 4px"]).replace("3", &(3 + i).to_string())));
    }
    css
}

/// `random_element`, sometimes a control.
fn random_control(r: &mut Rng, page: &mut Page) -> NodeId {
    let radio = |checked: bool| {
        let mut a = vec![("type".to_string(), "radio".to_string()), ("name".to_string(), "g".to_string()), ("required".to_string(), String::new())];
        if checked { a.push(("checked".into(), String::new())); }
        ("input", a)
    };
    let (tag, attrs) = match r.below(9) {
        0 => ("button", vec![]),
        1 => ("input", vec![("type".to_string(), "submit".to_string())]),
        2 => radio(false),
        3 => radio(true),
        4 => ("input", vec![("required".to_string(), String::new())]),
        5 => ("fieldset", vec![("disabled".to_string(), String::new())]),
        6 => ("fieldset", vec![]),
        7 => ("form", vec![]),
        _ => ("legend", vec![]),
    };
    let e = page.doc.create_element(tag, attrs);
    if matches!(tag, "fieldset" | "form" | "legend") {
        for _ in 0..1 + r.below(3) {
            let k = random_control(r, page);
            page.doc.append_child(e, k);
        }
    }
    e
}

/// A sheet where values, too, depend on the siblings, the parent or the place
/// in the document: what must not have relied on restyling every sibling.
fn value_sheet(r: &mut Rng) -> String {
    let props = [
        "width: calc(10px * sibling-index())", "height: calc(3px * sibling-count())", "--n: sibling-index()", "--n: sibling-count()", "--len: calc(5px * sibling-index())",
        "--own: calc(5px * sibling-count())", "margin-left: calc(1px * var(--n, 3))", "text-indent: var(--len, 2px)", "padding-top: var(--own, 1px)", "font-size: calc(10px + 1px * sibling-index())",
        "width: --twice(sibling-count())", "margin-top: --place()", "color: if(style(--n: 2): red; else: green)", "text-indent: inherit", "margin-left: inherit", "width: calc(1em * sibling-index())",
        "display: flex", "display: grid", "display: inline-block", "display: list-item; list-style-position: inside", "display: contents", "float: left", "order: sibling-index()", "display: none",
        "counter-increment: c", "counter-reset: c sibling-index()", "counter-set: c 7", "counter-reset: c",
        "container-type: inline-size; container-name: box", "container-name: other", "width: 50cqw",
        "position: relative; anchor-name: --a", "position: absolute; left: anchor(--a right, 3px)", "z-index: sibling-index(); position: relative", "color: rgb(calc(20 * sibling-index()) 0 0)",
        "quotes: '<' '>'", "text-indent: attr(data-x px, 4px)",
    ];
    let contents = ["counter(c)", "counters(c, '.')", "open-quote 'x'", "'x' close-quote", "counter(list-item)", "attr(class)", "'y'"];
    let mut css = String::from(
        "@property --len { syntax: '<length>'; inherits: true; initial-value: 1px } @property --own { syntax: '<length>'; inherits: false; initial-value: 2px }\n\
         @function --twice(--k) { result: calc(2px * var(--k)) } @function --place() { result: calc(1px * sibling-index()) }\n",
    );
    for _ in 0..4 + r.below(6) {
        // (Half of them match by nothing that a child list change flips: what the
        // value reads is then the only reason to restyle.)
        let mut selector = if r.below(2) == 0 { simple(r) } else { complex(r, 0) };
        let prop = match r.below(6) {
            0 => {
                selector.push_str(*r.pick(&["::before", "::after"]));
                format!("content: {}; {}", r.pick(&contents), r.pick(&props[..16]))
            }
            1 => {
                selector.push_str(*r.pick(&["::first-letter", "::first-line", "::marker"]));
                r.pick(&props[..12]).to_string()
            }
            _ => r.pick(&props).to_string(),
        };
        let rule = format!("{selector} {{ {prop} }}");
        css.push_str(&match r.below(10) {
            0 => format!("@container (min-width: 120px) {{ {rule} }}\n"),
            1 => format!("@container style(--n: 2) {{ {rule} }}\n"),
            2 => format!("@scope ({}) to ({}) {{ {rule} }}\n", complex(r, 1), complex(r, 1)),
            3 => format!("{} {{ &{} {{ {prop} }} }}\n", complex(r, 1), structural(r)),
            4 => format!(":nth-child({} of {}) {{ {prop} }}\n", r.pick(&["odd", "2", "n + 2"]), complex(r, 1)),
            _ => format!("{rule}\n"),
        });
    }
    css
}

fn random_element(r: &mut Rng, page: &mut Page, deep: usize) -> NodeId {
    // (Only the pages with controls have a form at the start.)
    if page.doc.element_by_id("controls").is_some() && r.below(2) == 0 {
        return random_control(r, page);
    }
    let mut attrs = Vec::new();
    if r.below(3) > 0 {
        let mut c = r.pick(&CLASSES).to_string();
        if r.below(3) == 0 {
            c = format!("{c} {}", r.pick(&CLASSES));
        }
        attrs.push(("class".to_string(), c));
    }
    if r.below(5) == 0 {
        attrs.push(("id".to_string(), format!("i{}", r.below(8))));
    }
    if r.below(4) == 0 {
        attrs.push(("slot".to_string(), "s".to_string()));
    }
    let tag = *r.pick(&TAGS);
    let e = page.doc.create_element(tag, attrs);
    if deep > 0 {
        for _ in 0..r.below(3) {
            let k = random_element(r, page, deep - 1);
            page.doc.append_child(e, k);
        }
    }
    if r.below(3) == 0 {
        let t = page.doc.create_text("text");
        page.doc.append_child(e, t);
    }
    e
}

/// The elements changes are made to: inside `#root` and in the shadow tree,
/// except the host and the slots (what is assigned to a slot stays).
fn places(page: &Page) -> Vec<NodeId> {
    let root = page.doc.element_by_id("root").unwrap();
    let host = page.doc.element_by_id("host").unwrap();
    let mut v: Vec<NodeId> = page.doc.descendants(root).collect();
    if let Some(shadow) = page.doc.shadow_root(host) {
        v.retain(|&n| n != host);
        let slots: Vec<NodeId> = page.doc.descendants(shadow).filter(|&n| page.doc.tag(n) == Some("slot")).collect();
        v.extend(page.doc.descendants(shadow).filter(|&n| page.doc.tag(n) != Some("style") && !slots.iter().any(|&s| page.doc.descendants(s).any(|d| d == n))));
    }
    v.retain(|&n| page.doc.element(n).is_some());
    v
}

fn change(r: &mut Rng, page: &mut Page, out: &mut Vec<NodeId>) -> String {
    let all = places(page);
    let fixed: Vec<NodeId> = {
        let (root, host) = (page.doc.element_by_id("root").unwrap(), page.doc.element_by_id("host").unwrap());
        let assigned = page.doc.shadow_root(host).is_some().then(|| page.doc.child_elements(host).collect::<Vec<_>>());
        // (A shadow root is a place for children, not a node to move.)
        [root, host].into_iter().chain(assigned.into_iter().flatten()).chain(page.doc.shadow_root(host)).collect()
    };
    let parent = *r.pick(&all);
    let kids: Vec<NodeId> = page.doc.children(parent).collect();
    let before = if kids.is_empty() || r.below(3) == 0 { None } else { Some(*r.pick(&kids)) };
    match r.below(10) {
        0..=2 => {
            let e = random_element(r, page, 2);
            page.doc.insert_before(parent, e, before);
            format!("insert <{}> {e} into {parent} before {before:?}", page.doc.tag(e).unwrap())
        }
        // Inserted and taken out again, as feature tests do.
        3 => {
            let e = random_element(r, page, 1);
            page.doc.insert_before(parent, e, before);
            page.doc.detach(e);
            if r.below(3) == 0 {
                page.doc.insert_before(parent, e, None);
            }
            format!("passing {e} in {parent}")
        }
        4 | 5 => {
            let e = *r.pick(&all);
            if fixed.contains(&e) || page.doc.parent(e).is_none() || page.doc.descendants(e).any(|n| fixed.contains(&n)) {
                return "nothing".into();
            }
            page.doc.detach(e);
            out.push(e);
            format!("remove {e}")
        }
        6 => {
            // Back from outside, perhaps to another parent.
            let Some(e) = out.pop() else { return "nothing".into() };
            if page.doc.parent(e).is_none() && page.doc.is_connected(parent) {
                page.doc.insert_before(parent, e, before.filter(|&b| b != e));
            }
            format!("bring back {e} to {parent}")
        }
        7 => {
            let e = *r.pick(&all);
            if fixed.contains(&e) || page.doc.descendants(e).any(|n| n == parent || fixed.contains(&n)) || before == Some(e) {
                return "nothing".into();
            }
            page.doc.insert_before(parent, e, before);
            format!("move {e} into {parent} before {before:?}")
        }
        8 => {
            let e = *r.pick(&all);
            if fixed.contains(&e) {
                return "nothing".into();
            }
            let c = *r.pick(&CLASSES);
            page.doc.set_attr(e, "class", Some(c));
            format!("class {c} on {e}")
        }
        _ => {
            let t = page.doc.create_text("more");
            page.doc.insert_before(parent, t, before);
            format!("text into {parent}")
        }
    }
}

fn sequences(seeds: std::ops::Range<u64>, doctype: &str, shadow: bool) {
    sequences_with(seeds, doctype, shadow, false, sheet);
}

fn sequences_with(seeds: std::ops::Range<u64>, doctype: &str, shadow: bool, controls: bool, sheet: fn(&mut Rng) -> String) {
    let mut failed = Vec::new();
    for seed in seeds.clone() {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed + 1).wrapping_mul(0x1234_5678_9ABC_DEF1));
        let (css, inner) = (sheet(&mut r), sheet(&mut r));
        let template = if shadow {
            format!("<template shadowrootmode=open><style>{inner} ::slotted(.a) {{ margin-top: 2px }}</style><p class=a>4</p><slot name=s><span>5</span></slot><section><p class=c>11</p></section><slot></slot><p class=b>6</p></template>")
        } else {
            String::new()
        };
        let html = format!(
            "{doctype}<html><head><style>{css}</style></head><body><div id=root><p class=a>1</p><div class=b><span>2</span><span class=c>3</span></div>\
             <div id=host class=c>{template}<span class=a slot=s>7</span><p>8</p></div><section class=d><p>9</p></section></div><p class=b>10</p></body></html>"
        );
        let html = if controls {
            html.replace("</section></div>", "</section><form id=controls><button>1</button><input type=radio name=g required><fieldset><legend><input required></legend><input type=radio name=g></fieldset></form></div>")
        } else {
            html
        };
        let (engine, mut page) = load(&html);
        assert_eq!(page.doc.shadow_root(page.doc.element_by_id("host").unwrap()).is_some(), shadow, "the shadow tree");
        let mut out = Vec::new();
        for step in 0..14 {
            let mut done = Vec::new();
            for _ in 0..1 + r.below(4) * r.below(3) {
                // (Only the sheets of `names_sheet` ask for the attribute.)
                let names = css.contains("data-x") && r.below(2) == 0;
                done.push(if names { rename(&mut r, &mut page) } else { change(&mut r, &mut page, &mut out) });
            }
            engine.restyle(&mut page);
            if let Err(e) = engine.check_incremental(&mut page) {
                failed.push(format!("seed {seed} step {step}: {e}\nchanges: {done:#?}\nsheet:\n{css}\nshadow sheet:\n{inner}"));
                break;
            }
        }
    }
    for f in &failed {
        eprintln!("{}", f.lines().next().unwrap_or_default());
    }
    let shown = failed.iter().min_by_key(|f| f.len()).cloned().unwrap_or_default();
    assert!(failed.is_empty(), "{} of {} sequences differ from a full restyle; the shortest:\n{shown}", failed.len(), seeds.count());
}

#[test]
fn random_child_changes_match_a_full_restyle() {
    sequences(0..500, "<!doctype html>", false);
}

#[test]
fn random_child_changes_match_a_full_restyle_in_quirks_mode() {
    sequences(1000..1150, "", false);
}

#[test]
fn random_child_changes_in_a_shadow_tree_match_a_full_restyle() {
    sequences(2000..2300, "<!doctype html>", true);
}

#[test]
fn random_child_changes_match_a_full_restyle_with_values_that_depend_on_siblings() {
    sequences_with(3000..3600, "<!doctype html>", false, false, value_sheet);
}

#[test]
fn random_child_changes_match_a_full_restyle_with_compounds_that_name_nothing() {
    sequences_with(7000..7600, "<!doctype html>", false, false, unnamed_sheet);
}

#[test]
fn random_child_changes_in_a_shadow_tree_match_a_full_restyle_with_compounds_that_name_nothing() {
    sequences_with(8000..8300, "<!doctype html>", true, false, unnamed_sheet);
}

#[test]
fn random_names_and_child_changes_match_a_full_restyle() {
    sequences_with(9000..10000, "<!doctype html>", false, false, names_sheet);
}

#[test]
fn random_names_and_child_changes_in_a_shadow_tree_match_a_full_restyle() {
    sequences_with(10000..10500, "<!doctype html>", true, false, names_sheet);
}

#[test]
fn random_child_changes_match_a_full_restyle_with_controls() {
    sequences_with(5000..5500, "<!doctype html>", false, true, form_sheet);
}

/// Found by a longer run: a slot hidden by a rule about its place.
#[test]
fn a_sequence_that_hides_a_slot_matches_a_full_restyle() {
    sequences(73814..73815, "<!doctype html>", true);
}

/// Found by a longer run: a legend's box kept from the last layout that was
/// not the rendered legend any more.
#[test]
fn a_sequence_that_moves_a_legend_matches_a_full_restyle() {
    sequences_with(247371..247372, "<!doctype html>", false, true, form_sheet);
}

#[test]
fn random_child_changes_in_a_shadow_tree_match_a_full_restyle_with_values_that_depend_on_siblings() {
    sequences_with(4000..4300, "<!doctype html>", true, false, value_sheet);
}

/// A page of 40 sections with 20 paragraphs each.
fn long_page(css: &str) -> (Engine, Page) {
    let section = format!("<div class=section><h2>t</h2>{}</div>", "<p class=item><span>x</span></p>".repeat(20));
    load(&format!("<!doctype html><html><head><style>{css}</style></head><body>{}</body></html>", section.repeat(40)))
}

fn restyled(engine: &Engine, page: &mut Page, what: &str, change: impl FnOnce(&mut Page)) -> u64 {
    let before = page.incr.stats.elements_restyled;
    let full = page.incr.stats.style_full;
    change(page);
    engine.restyle(page);
    if let Err(e) = engine.check_incremental(page) {
        panic!("{what}: {e}");
    }
    assert_eq!(page.incr.stats.style_full, full, "{what}: restyled everything");
    page.incr.stats.elements_restyled - before
}

/// One node appended to `<body>`, or passing through the document, does not
/// restyle what is inside its siblings because of rules about other elements.
#[test]
fn a_node_appended_to_the_body_restyles_few_elements() {
    let (engine, mut page) = long_page(
        ".grid > :first-child * { color: red } .menu:last-child * { color: blue } ul:nth-last-child(2) * { margin: 1px }
         * + .note * { padding: 1px } script:last-of-type ~ * * { color: green } .x:not(.y:last-child) * { margin: 2px }
         .wide:last-of-type > * { margin: 3px }",
    );
    let body = page.doc.body().unwrap();
    let html = page.doc.parent(body).unwrap();
    for tag in ["script", "div"] {
        let n = restyled(&engine, &mut page, tag, |page| {
            let s = page.doc.create_element(tag, vec![]);
            page.doc.append_child(body, s);
        });
        assert!(n <= 45, "<{tag}> appended: {n} elements");
    }
    let n = restyled(&engine, &mut page, "passing", |page| {
        let s = page.doc.create_element("div", vec![]);
        page.doc.append_child(html, s);
        page.doc.detach(s);
    });
    assert!(n <= 3, "a <div> passing through <html>: {n} elements");
}

/// A `<div>` that a script appends to `<body>`, measures and removes: rules whose compound names nothing but
/// asks a class of an ancestor (or of the same element, around a `:not()`) that `<body>` does not have.
#[test]
fn a_probe_in_the_body_restyles_few_elements_with_rules_about_other_parents() {
    for css in [
        ".grid > :not(:last-child) .stack > :not(:last-child) { color: red }",
        ".grid > :not(:last-child) * { color: red }",
        ".grid > div:last-child * { color: red }",
        ".grid > :first-child ~ * > * { color: red }",
        ".grid { > :not(:last-child) { & > * { color: red } } }",
        ":is(.grid) :nth-last-child(2) * { color: red }",
        ".edit .field :has([data-x]) > fieldset { color: red } .edit :has(> p + :last-child b) * { color: blue }",
        ".head:not(:has(.hidden)) * { color: red } .edit .field :has(.a ~ :last-child b) * { color: blue }",
        "body .item:not(:last-child) * { color: red }",
        "body:not(.edit) .item:not(:nth-last-child(2)) :is(div, p) { color: red }",
        ":is(.grid, .list) > :not(:last-child) * { color: red }",
        ":is(body .grid, body .list) :nth-last-child(2) * { color: red }",
    ] {
        let (engine, mut page) = long_page(css);
        let body = page.doc.body().unwrap();
        let mut probe = 0;
        // (The first change of a page asks every `:has()` for the first time.)
        for round in 0..3 {
            let n = restyled(&engine, &mut page, css, |page| {
                probe = page.doc.create_element("div", vec![("id".into(), "probe".into())]);
                page.doc.append_child(body, probe);
            });
            assert!(n <= 45, "{css}: appended, round {round}: {n} elements");
            let n = restyled(&engine, &mut page, css, |page| page.doc.detach(probe));
            assert!(n <= 45, "{css}: removed, round {round}: {n} elements");
        }
    }
}

/// A class that every element has tells nothing of an ancestor: the others of its compound do, also for
/// the siblings inside a nested selector.
#[test]
fn a_probe_in_the_body_restyles_few_elements_when_all_share_a_class() {
    for css in [
        ".dir.grid > :last-child * { color: red }",
        ".grid.dir > :not(:last-child) * { color: red }",
        "div.dir.grid :nth-last-child(2) * { color: red }",
        ".dir.grid > :is(:has(~ .note) ~ .item) * { color: red }",
        ".dir.grid > :is(:has(~ .note) ~ :is(div, p)) { color: red }",
        ".dir.grid > :is(:last-child ~ *) * { color: red }",
        ".dir.edit .dir:has(.dir.x) > p { color: red }",
        // What is right of a `>` must be a child of the element that flips.
        "div:nth-of-type(odd) > header > div { color: red }",
        "div:nth-last-of-type(odd) > .main.dir:nth-child(1) > div p { color: red }",
        "div:is(:nth-last-child(even)) > :is(nav, .menu) * { color: red }",
    ] {
        let (engine, mut page) = long_page(css);
        let body = page.doc.body().unwrap();
        for n in page.doc.descendants(page.doc.html_element().unwrap()).collect::<Vec<_>>() {
            if let Some(class) = page.doc.element(n).map(|e| e.attr("class").unwrap_or("").to_string()) {
                page.doc.set_attr(n, "class", Some(&format!("dir {class}")));
            }
        }
        engine.restyle(&mut page);
        let mut probe = 0;
        // (The first change of a page asks every `:has()` for the first time.)
        for round in 0..3 {
            let n = restyled(&engine, &mut page, css, |page| {
                probe = page.doc.create_element("div", vec![("class".into(), "dir".into())]);
                page.doc.append_child(body, probe);
            });
            assert!(n <= 45, "{css}: appended, round {round}: {n} elements");
            let n = restyled(&engine, &mut page, css, |page| page.doc.detach(probe));
            assert!(n <= 45, "{css}: removed, round {round}: {n} elements");
        }
    }
}

/// A `:has()` of the root, or of a compound of several names, is not a reason to restyle all that is below a
/// change in the body.
#[test]
fn a_has_of_the_root_does_not_restyle_the_body() {
    let (engine, mut page) = long_page(
        ":root:has(> body > .open) { --x: 1 } :root:has(.shut) .grid * { color: red } .section.wide:has(.k) p { color: blue }
        :root:has(> body > :nth-last-child(2).open) .item { margin: 2px }",
    );
    let body = page.doc.body().unwrap();
    // (The first change of a page asks every `:has()` for the first time.)
    for class in ["first", "second"] {
        let probe = page.doc.create_element("div", Vec::new());
        page.doc.set_attr(probe, "class", Some(class));
        let n = restyled(&engine, &mut page, class, |page| page.doc.append_child(body, probe));
        assert!(class == "first" || n <= 100, "{n} elements for a probe");
    }
    for class in ["open", "shut", "k", ""] {
        let probe = page.doc.create_element("div", Vec::new());
        page.doc.set_attr(probe, "class", Some(class));
        restyled(&engine, &mut page, class, |page| page.doc.append_child(body, probe));
    }
}

/// An attribute that changes on an element without the other names of the compound restyles nothing else; with
/// them it does, also when it gets or loses one with the same change.
#[test]
fn an_attribute_counts_with_the_names_of_its_compound() {
    let (engine, mut page) = long_page(".slide[aria-hidden] p { color: red } div.slide[aria-hidden=true] ~ * span { margin: 1px } #s[aria-hidden] p { padding: 1px }");
    let section = page.doc.descendants(page.doc.html_element().unwrap()).find(|&n| page.doc.attr(n, "class") == Some("section")).unwrap();
    let n = restyled(&engine, &mut page, "without the class", |page| page.doc.set_attr(section, "aria-hidden", Some("true")));
    assert!(n <= 1, "{n} elements");
    for (what, class, hidden) in [
        ("gets the class", "section slide", Some("true")), ("loses the attribute", "section slide", None), ("gets both", "section", Some("true")),
        ("gets the class again", "slide", Some("true")), ("loses both", "section", None), ("gets both at once", "slide", Some("true")), ("loses the class", "", Some("true")),
    ] {
        restyled(&engine, &mut page, what, |page| {
            page.doc.set_attr(section, "class", Some(class));
            page.doc.set_attr(section, "aria-hidden", hidden);
        });
    }
}

/// The same rules where the parent is the one they ask for, also when it gets the class with the same change.
#[test]
fn rules_about_a_parent_follow_the_children_of_that_parent() {
    let css = "body .k:not(:last-child) * { letter-spacing: 1px } :is(.grid, .list) > :not(:first-child) * { word-spacing: 1px } .grid > :not(:last-child) * { color: red } .grid :last-child > * { margin: 1px } .grid > div:first-child { padding: 1px }
        .grid :has(> .k) * { color: blue } .grid { > :nth-child(2) { & > * { margin: 4px } } }";
    let (engine, mut page) = load(&format!(
        "<!doctype html><html><head><style>{css}</style></head><body><main id=m><div><p><b>1</b></p></div><div><p><b>2</b></p></div></main></body></html>"
    ));
    let m = page.doc.element_by_id("m").unwrap();
    let new = |page: &mut Page| {
        let (d, p) = (page.doc.create_element("div", vec![]), page.doc.create_element("p", vec![("class".into(), "k".into())]));
        page.doc.append_child(d, p);
        d
    };
    let mut last = 0;
    restyled(&engine, &mut page, "a child without the class", |page| {
        last = new(page);
        page.doc.append_child(m, last);
    });
    restyled(&engine, &mut page, "the class and another child", |page| {
        page.doc.set_attr(m, "class", Some("grid"));
        last = new(page);
        page.doc.append_child(m, last);
    });
    let n = restyled(&engine, &mut page, "a child with the class", |page| {
        last = new(page);
        page.doc.append_child(m, last);
    });
    assert!(n >= 4, "the former last child and what is in it: {n} elements");
    restyled(&engine, &mut page, "the class and a child go", |page| {
        page.doc.set_attr(m, "class", None);
        page.doc.detach(last);
    });
}

/// `:last-of-type` depends on the siblings of the same type only.
#[test]
fn of_type_rules_reach_siblings_of_the_type_only() {
    let (engine, mut page) = long_page("body > :last-of-type * { color: red }");
    let body = page.doc.body().unwrap();
    let n = restyled(&engine, &mut page, "script", |page| {
        let s = page.doc.create_element("script", vec![]);
        page.doc.append_child(body, s);
    });
    assert!(n <= 45, "<script> appended: {n} elements");
}

/// Controls in the first legend of a disabled fieldset are enabled: which
/// legend is the first changes with the fieldset's children.
#[test]
fn another_first_legend_disables_the_controls_of_the_former_one() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>:disabled { color: red } :enabled + b { color: blue }</style></head><body>\
         <fieldset id=f disabled><legend id=l><p><input><b>1</b></p></legend><legend><input><b>2</b></legend></fieldset></body></html>",
    );
    let (f, l) = (page.doc.element_by_id("f").unwrap(), page.doc.element_by_id("l").unwrap());
    let new = page.doc.create_element("legend", vec![]);
    restyled(&engine, &mut page, "a new first legend", |page| page.doc.insert_before(f, new, Some(l)));
    restyled(&engine, &mut page, "the first legend removed", |page| page.doc.detach(new));
    restyled(&engine, &mut page, "the first legend moved to the end", |page| {
        page.doc.detach(l);
        page.doc.append_child(f, l);
    });
}

/// What moves into the fallback content of a slot in use is not rendered.
#[test]
fn a_node_moved_into_unused_fallback_content_loses_its_style() {
    let (engine, mut page) = load(
        "<!doctype html><html><body><div id=host><template shadowrootmode=open><slot><b>x</b></slot></template><span id=used>1</span></div><p id=a><i>2</i></p></body></html>",
    );
    let (host, used, a) = (page.doc.element_by_id("host").unwrap(), page.doc.element_by_id("used").unwrap(), page.doc.element_by_id("a").unwrap());
    let root = page.doc.shadow_root(host).unwrap();
    let slot = page.doc.child_elements(root).next().unwrap();
    restyled(&engine, &mut page, "into the slot", |page| {
        page.doc.detach(a);
        page.doc.append_child(slot, a);
    });
    assert!(page.styles.get(a).is_none());
    restyled(&engine, &mut page, "the slot is free", |page| page.doc.detach(used));
    assert!(page.styles.get(a).is_some());
}

/// What is assigned to a slot is hidden with it, or with what the slot is in,
/// though it is a child of the host.
#[test]
fn what_is_in_a_hidden_slot_loses_its_style() {
    for inner in ["<slot></slot>", "<div><slot></slot><u></u></div>"] {
        let html = format!("<!doctype html><html><head></head><body><div id=host><template shadowrootmode=open><style>*:last-child {{ display: none }}</style>{inner}<i>2</i></template><span id=c><b id=b>1</b></span></div></body></html>");
        let (engine, mut page) = load(&html);
        let id = |page: &Page, id| page.doc.element_by_id(id).unwrap();
        let (c, b) = (id(&page, "c"), id(&page, "b"));
        let root = page.doc.shadow_root(id(&page, "host")).unwrap();
        let i = page.doc.child_elements(root).last().unwrap();
        assert!(page.styles.get(c).is_some() && page.styles.get(b).is_some(), "{inner}");
        restyled(&engine, &mut page, "hidden", |page| page.doc.detach(i));
        assert!(page.styles.get(c).is_none() && page.styles.get(b).is_none(), "{inner}: hidden");
        restyled(&engine, &mut page, "shown again", |page| page.doc.append_child(root, i));
        assert!(page.styles.get(c).is_some() && page.styles.get(b).is_some(), "{inner}: shown again");
    }
}

/// A child of a host whose slot goes has left the flat tree: it keeps no style,
/// also when the same changes took the slot's place out of the shadow tree.
#[test]
fn a_child_whose_slot_is_gone_loses_its_style() {
    let page = "<!doctype html><html><head><style>span { color: red }</style></head><body><div id=host><template shadowrootmode=open><div><div><slot></slot></div></div></template><span id=c><b>1</b></span></div></body></html>";
    // (The wrapper of the slot's wrapper, the wrapper and the slot.)
    let parts = |page: &Page| {
        let root = page.doc.shadow_root(page.doc.element_by_id("host").unwrap()).unwrap();
        let outer = page.doc.child_elements(root).next().unwrap();
        let inner = page.doc.child_elements(outer).next().unwrap();
        (outer, inner, page.doc.child_elements(inner).next().unwrap())
    };
    let changes: [(&str, fn(&mut Page, NodeId, NodeId, NodeId)); 4] = [
        ("the slot removed", |page, _, _, slot| page.doc.detach(slot)),
        ("the slot, then its wrapper", |page, _, inner, slot| {
            page.doc.detach(slot);
            page.doc.detach(inner);
        }),
        ("the slot, then the wrapper of its wrapper", |page, outer, _, slot| {
            page.doc.detach(slot);
            page.doc.detach(outer);
        }),
        ("the slot taken to the body, then its wrapper removed", |page, _, inner, slot| {
            let body = page.doc.body().unwrap();
            page.doc.detach(slot);
            page.doc.append_child(body, slot);
            page.doc.detach(inner);
        }),
    ];
    for (what, change) in changes {
        let (engine, mut page) = load(page);
        let c = page.doc.element_by_id("c").unwrap();
        let (outer, inner, slot) = parts(&page);
        assert!(page.styles.get(c).is_some());
        restyled(&engine, &mut page, what, |page| change(page, outer, inner, slot));
        assert!(page.styles.get(c).is_none(), "{what}");
    }
}

/// The same for a slot that is a child of an inner host, forwarding to its slot.
#[test]
fn a_child_whose_forwarding_slot_is_gone_loses_its_style() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>span { color: red }</style></head><body><div id=host><template shadowrootmode=open><div><template shadowrootmode=open><slot></slot></template><slot></slot></div></template><span id=c>1</span></div></body></html>",
    );
    let c = page.doc.element_by_id("c").unwrap();
    let root = page.doc.shadow_root(page.doc.element_by_id("host").unwrap()).unwrap();
    let inner = page.doc.child_elements(root).next().unwrap();
    let slot = page.doc.child_elements(inner).next().unwrap();
    assert!(page.styles.get(c).is_some());
    restyled(&engine, &mut page, "the forwarding slot removed", |page| page.doc.detach(slot));
    assert!(page.styles.get(c).is_none());
}

/// `sibling-index()` and `sibling-count()` in each kind of value, on a page
/// without a rule that matches by the siblings: `(css, markup)`, where `#t` has
/// two element siblings before it and one after.
const COUNTING: [(&str, &str); 13] = [
    ("#t { width: calc(10px * sibling-index()); height: calc(10px * sibling-count()) }", "<i id=t>t</i>"),
    ("#t { --n: sibling-count(); width: calc(10px * var(--n)) }", "<i id=t>t</i>"),
    ("#t { --n: sibling-index() } #t b { width: calc(10px * var(--n)) }", "<i id=t><b>t</b></i>"),
    ("@property --l { syntax: '<length>'; inherits: true; initial-value: 0px } #t { --l: calc(10px * sibling-count()) } #t b { width: var(--l) }", "<i id=t><b>t</b></i>"),
    ("@function --f() { result: calc(10px * sibling-count()) } #t { width: --f() }", "<i id=t>t</i>"),
    ("#t { font-size: calc(10px * sibling-index()) }", "<i id=t><b>t</b></i>"),
    ("#t::before { content: 'x'; margin-left: calc(10px * sibling-count()) }", "<i id=t>t</i>"),
    ("#t::first-line { font-size: calc(10px * sibling-index()) }", "<p id=t>t</p>"),
    ("#t::first-letter { font-size: calc(10px * sibling-count()) }", "<p id=t>t</p>"),
    ("", "<i id=t style='width: calc(10px * sibling-count())'>t</i>"),
    ("", "<div id=t><template shadowrootmode=open><style>:host { width: calc(10px * sibling-count()); height: calc(10px * sibling-index()) }</style>x</template></div>"),
    ("i { width: calc(10px * sibling-index()) }", "<i id=t>t</i>"),
    ("@container style(--n: 3) { b { color: red } } @property --n { syntax: '<integer>'; inherits: true; initial-value: 0 } #t { --n: sibling-index() }", "<i id=t><b>t</b></i>"),
];

#[test]
fn values_that_count_siblings_follow_the_child_list() {
    for (css, target) in COUNTING {
        let (engine, mut page) = load(&format!(
            "<!doctype html><html><head><style>i, b {{ display: block }} .r {{ color: red }} .s {{ --other: 1; color: blue }} {css}</style></head><body><div id=p><i id=a>a</i><i id=b>b</i>{target}<i id=z>z</i></div></body></html>"
        ));
        let id = |page: &Page, id: &str| page.doc.element_by_id(id).unwrap();
        let (p, a, b, z) = (id(&page, "p"), id(&page, "a"), id(&page, "b"), id(&page, "z"));
        restyled(&engine, &mut page, &format!("{css}: a sibling before it removed"), |page| page.doc.detach(a));
        restyled(&engine, &mut page, &format!("{css}: the sibling after it removed"), |page| page.doc.detach(z));
        restyled(&engine, &mut page, &format!("{css}: a sibling put first"), |page| page.doc.insert_before(p, a, Some(b)));
        restyled(&engine, &mut page, &format!("{css}: a sibling put last"), |page| page.doc.append_child(p, z));
        restyled(&engine, &mut page, &format!("{css}: a sibling moved from before to after it"), |page| page.doc.insert_before(p, b, None));
        // Something else restyles the element, and what it reads is still known.
        let t = id(&page, "t");
        for class in ["r", "s"] {
            restyled(&engine, &mut page, &format!("{css}: another style of its own"), |page| page.doc.set_attr(t, "class", Some(class)));
            restyled(&engine, &mut page, &format!("{css}: a sibling removed after that"), |page| page.doc.detach(a));
            restyled(&engine, &mut page, &format!("{css}: another style of its parent"), |page| page.doc.set_attr(p, "class", Some(class)));
            restyled(&engine, &mut page, &format!("{css}: a sibling added after that"), |page| page.doc.insert_before(p, a, Some(t)));
        }
        restyled(&engine, &mut page, &format!("{css}: many changes"), |page| {
            for _ in 0..6 {
                let e = page.doc.create_element("i", vec![]);
                page.doc.append_child(p, e);
            }
        });
    }
}

/// The same for what is slotted or exposed as a part.
#[test]
fn values_that_count_siblings_follow_the_child_list_across_shadow_trees() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>#host::part(x) { width: calc(10px * sibling-count()) }</style></head><body><div id=host><template shadowrootmode=open>\
         <style>::slotted(p) { width: calc(10px * sibling-index()); height: calc(10px * sibling-count()) }</style><section><u id=u></u><b part=x>x</b></section><slot></slot></template>\
         <p id=a>1</p><p>2</p></div></body></html>",
    );
    let (host, a) = (page.doc.element_by_id("host").unwrap(), page.doc.element_by_id("a").unwrap());
    let root = page.doc.shadow_root(host).unwrap();
    let section = page.doc.descendants(root).find(|&n| page.doc.tag(n) == Some("section")).unwrap();
    restyled(&engine, &mut page, "a slotted sibling removed", |page| page.doc.detach(a));
    restyled(&engine, &mut page, "a slotted sibling added", |page| page.doc.append_child(host, a));
    let u = page.doc.create_element("u", vec![]);
    restyled(&engine, &mut page, "a sibling of the part added", |page| page.doc.append_child(section, u));
    restyled(&engine, &mut page, "a sibling of the part removed", |page| page.doc.detach(u));
}

/// Only the elements with such values restyle, not their siblings.
#[test]
fn values_that_count_siblings_restyle_only_the_elements_with_them() {
    let (engine, mut page) = long_page("#one { width: calc(10px * sibling-count()) }");
    let body = page.doc.body().unwrap();
    let plain = restyled(&engine, &mut page, "without one", |page| {
        let s = page.doc.create_element("div", vec![]);
        page.doc.append_child(body, s);
    });
    let first = page.doc.child_elements(body).next().unwrap();
    restyled(&engine, &mut page, "an element gets one", |page| page.doc.set_attr(first, "id", Some("one")));
    let with = restyled(&engine, &mut page, "with one", |page| {
        let s = page.doc.create_element("div", vec![]);
        page.doc.append_child(body, s);
    });
    assert_eq!(with, plain + 1, "{plain} elements without one");
}

/// A letter an ancestor's `::first-letter` took stays in the block that holds
/// it, which is not used again even where the counters are the same.
#[test]
fn a_letter_taken_by_an_ancestor_is_taken_once_on_a_page_with_counters() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>div::first-letter { margin-left: 3px } b::before { content: counter(c) }</style></head><body>\
         <div id=a><div><div><p>1</p></div></div></div><b>x</b></body></html>",
    );
    let a = page.doc.element_by_id("a").unwrap();
    for i in 0..3 {
        restyled(&engine, &mut page, &format!("change {i}"), |page| {
            let e = page.doc.create_element("b", vec![]);
            page.doc.append_child(a, e);
        });
    }
}

/// `content: attr()` shows the attribute: another value is another text with
/// the same computed style.
#[test]
fn generated_content_follows_the_attribute_it_shows() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>#a::after { content: attr(data-n) } #b::before { content: 'c ' attr(class) }</style></head><body><p id=a data-n=1>x</p><p id=b class=k>y</p></body></html>",
    );
    let (a, b) = (page.doc.element_by_id("a").unwrap(), page.doc.element_by_id("b").unwrap());
    restyled(&engine, &mut page, "data-n", |page| page.doc.set_attr(a, "data-n", Some("234")));
    restyled(&engine, &mut page, "class", |page| page.doc.set_attr(b, "class", Some("longer")));
}

/// A size query for a pseudo-element of an inline element with
/// `container-type` answers the same when the element styles again.
#[test]
fn a_size_query_of_a_pseudo_element_answers_the_same_after_a_restyle() {
    let (engine, mut page) = load(
        "<!doctype html><html><head><style>#c, #i { container-type: inline-size } @container (min-width: 120px) { #i::before { content: 'b' } } .r { color: red }</style></head>\
         <body><div id=c><span id=i>x</span></div></body></html>",
    );
    let i = page.doc.element_by_id("i").unwrap();
    restyled(&engine, &mut page, "class", |page| page.doc.set_attr(i, "class", Some("r")));
    restyled(&engine, &mut page, "no class", |page| page.doc.set_attr(i, "class", None));
}
