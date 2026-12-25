//! Incremental layout with `::first-line` and `::first-letter`, compared
//! with a layout from scratch.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

/// Random insertions, removals, class and text changes among blocks whose
/// `::first-line` and `::first-letter` reach into their first descendants.
#[test]
fn first_lines_and_letters_follow_the_changes_before_them() {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = false;
    let mut failed = Vec::new();
    for seed in 1..=120u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut below = |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
        };
        let html = "<!doctype html><style>.a::first-line { color: rgb(1, 1, 1) } .b::first-line { background: rgba(0, 0, 255, 0.5) }
            .c::first-line { color: rgb(2, 2, 2); font-size: 20px } .d::first-letter { color: rgb(3, 3, 3); font-size: 30px } .f { float: left } .r { color: red }</style>
            <div id=root><div class='a b'><div><p>one <b class=r>two</b></p></div><p>three</p></div><section class=d><p>four</p></section></div>";
        let mut p = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 300.0 });
        let root = p.doc.element_by_id("root").unwrap();
        for step in 0..12 {
            let all: Vec<_> = p.doc.descendants(root).filter(|&n| p.doc.element(n).is_some()).collect();
            let at = all[below(all.len())];
            let before = p.doc.children(at).next();
            let class = ["", "a", "b", "c", "d", "a d", "f", "r", "a b"][below(9)];
            let what = below(5);
            match what {
                0 | 1 => {
                    let n = p.doc.create_element(["div", "p", "span"][below(3)], vec![("class".into(), class.into())]);
                    if below(4) > 0 {
                        let t = p.doc.create_text("new text");
                        p.doc.append_child(n, t);
                    }
                    p.doc.insert_before(at, n, if what == 0 { before } else { None });
                }
                2 if at != root && all.len() > 3 => p.doc.detach(at),
                3 => {
                    let t = p.doc.create_text("x ");
                    p.doc.insert_before(at, t, before);
                }
                _ => p.doc.set_attr(at, "class", Some(class)),
            }
            e.restyle(&mut p);
            if let Err(m) = e.check_incremental(&mut p) {
                failed.push(format!("seed {seed} step {step} change {what} '{class}' on {at}: {m}"));
                break;
            }
        }
    }
    assert!(failed.is_empty(), "{} of 120 sequences differ, the shortest:\n{}", failed.len(), failed.iter().min_by_key(|f| f.len()).unwrap());
}
