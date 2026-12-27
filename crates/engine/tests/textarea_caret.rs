//! The caret, the selection and the presses of a `<textarea>` follow its lines.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(value: &str) -> (Page, usize) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    let mut page = engine.load_html(
        "<!doctype html><style>body{margin:0}textarea{font:20px/30px sans-serif;width:200px;height:240px;padding:5px;border:0;display:block}</style><textarea id=t placeholder=hint></textarea>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 640., height: 360. },
    );
    let area = page.doc.element_by_id("t").unwrap();
    page.set_control_text(area, value);
    engine.restyle(&mut page);
    (page, area)
}

/// The line (from 0) of the caret at every offset given.
fn lines(page: &Page, area: usize, at: &[usize]) -> Vec<f32> {
    at.iter().map(|&at| {
        let caret = page.textarea_caret(&page.fonts, area, at).unwrap();
        assert!((caret.h - 30.0).abs() < 0.6, "as tall as its line, not as the box: {caret:?}");
        ((caret.y - 5.0) / 30.0).round()
    }).collect()
}

#[test]
fn the_caret_is_on_its_line_and_as_tall() {
    let (page, area) = load("");
    assert_eq!(lines(&page, area, &[0]), [0.0]);
    let (page, area) = load("ab\ncd");
    assert_eq!(lines(&page, area, &[0, 2, 3, 5]), [0.0, 0.0, 1.0, 1.0]);
    let x = |at| page.textarea_caret(&page.fonts, area, at).unwrap().x;
    assert!((x(0) - 5.0).abs() < 0.01 && (x(3) - 5.0).abs() < 0.01 && x(5) > x(4) && x(4) > x(3));
    // Empty lines, in the middle and at the end.
    let (page, area) = load("ab\n\ncd\n\n");
    assert_eq!(lines(&page, area, &[2, 3, 4, 6, 7, 8]), [0.0, 1.0, 2.0, 2.0, 3.0, 4.0]);
    let (page, area) = load("\nx");
    assert_eq!(lines(&page, area, &[0, 1, 2]), [0.0, 1.0, 1.0]);
}

#[test]
fn a_wrapped_line_and_spaces_keep_the_offsets() {
    let value = "wwwwwwww wwwwwwww  b  \n é😀 z";
    let (page, area) = load(value);
    let all: Vec<usize> = value.char_indices().map(|(at, _)| at).chain([value.len()]).collect();
    let on = lines(&page, area, &all);
    assert!(on.windows(2).all(|w| w[0] <= w[1]), "{on:?}");
    assert_eq!(lines(&page, area, &[0, value.find('b').unwrap()]), [0.0, 1.0]);
    let last = value.find('\n').unwrap() + 1;
    assert_eq!(lines(&page, area, &[last, value.len()]), [2.0, 2.0]);
    // A press on the caret of every letter finds that letter.
    for (at, _) in value.char_indices().filter(|(_, c)| !c.is_whitespace()) {
        let caret = page.textarea_caret(&page.fonts, area, at).unwrap();
        assert_eq!(page.textarea_index_at(&page.fonts, area, caret.x + 0.1, caret.y + 15.0), at);
    }
}

#[test]
fn presses_and_line_keys_go_to_the_line_they_name() {
    let (page, area) = load("abcd\n\nabcd");
    let at = |x, y| page.textarea_index_at(&page.fonts, area, x, y);
    assert_eq!([at(5.0, 20.0), at(190.0, 20.0), at(190.0, 50.0), at(5.0, 80.0), at(190.0, 80.0), at(190.0, 200.0)], [0, 4, 5, 6, 10, 10]);
    let step = |from, by| page.textarea_line_step(&page.fonts, area, from, by);
    assert_eq!([step(4, 1), step(5, 1), step(8, -1), step(2, -1), step(8, 1)], [5, 6, 5, 0, 10]);
    assert_eq!([page.textarea_line_ends(area, 2), page.textarea_line_ends(area, 5), page.textarea_line_ends(area, 9)], [(0, 4), (5, 5), (6, 10)]);
}

#[test]
fn a_selection_has_a_box_for_each_line() {
    let (page, area) = load("abcd\n\nabcd");
    let boxes = page.textarea_selection(&page.fonts, area, 2, 8);
    assert_eq!(boxes.iter().map(|r| ((r.y - 5.0) / 30.0).round()).collect::<Vec<_>>(), [0.0, 1.0, 2.0]);
    assert!(boxes[0].x > boxes[2].x && boxes.iter().all(|r| r.w > 0.0 && r.h < 31.0), "{boxes:?}");
    assert_eq!(page.textarea_selection(&page.fonts, area, 1, 3).len(), 1);
}
