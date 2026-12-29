//! What the caret of an editable element costs: nothing of a long document is
//! looked through for it when a frame is painted, and a page nobody writes in
//! pays nothing.
use super::tiled_base::stats;
use super::*;

const PARAGRAPHS: usize = 20_000;

/// Thirty paints that scroll and thirty that change a color, over a long
/// editable document; `write`: with the caret in its middle.
fn cost(tab: u64, write: bool) -> super::super::worker::PaintStats {
    let text: String = (0..PARAGRAPHS).map(|n| format!("<p>Paragraph {n} of a long text")).collect();
    let focus = if write { "e.focus();getSelection().collapse(e.children[10000].firstChild,4);" } else { "" };
    let html = format!("<!doctype html><body style='margin:0;font:16px/20px sans-serif'><b id=b style='position:absolute;top:0;left:0'>mark</b><div id=e contenteditable style='outline:0'>{text}</div><script>{focus}</script>");
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, &html);
    wait_for(&rx, tab, Duration::from_secs(120), is_frame).expect("first frame");
    h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
    settle(&h, &rx, tab);
    let before = stats(tab);
    for n in 1..=30 {
        let y = n as f32 * 7.0;
        h.send(ToContent::Scroll { x: 0.0, y });
        settle(&h, &rx, tab);
    }
    h.send(ToContent::Scroll { x: 0.0, y: 0.0 });
    settle(&h, &rx, tab);
    for n in 0..30 {
        h.send(ToContent::Eval(format!("b.style.color='rgb({n},0,200)'")));
        settle(&h, &rx, tab);
    }
    let mut spent = stats(tab);
    spent.full -= before.full;
    spent.partial -= before.partial;
    spent.partial_area -= before.partial_area;
    spent.tiles_rastered -= before.tiles_rastered;
    spent.skipped -= before.skipped;
    println!("COST write={write} full={} partial={} area={} tiles={} skipped={}", spent.full, spent.partial, spent.partial_area, spent.tiles_rastered, spent.skipped);
    spent.caret_looks -= before.caret_looks;
    println!("COST write={write} caret_looks={}", spent.caret_looks);
    spent
}

#[test]
fn a_long_document_is_not_looked_through_for_the_caret() {
    assert_eq!(cost(37_301, false).caret_looks, 0);
    // Its paragraph has one piece of text. A color is a change: it is found again.
    let spent = cost(37_302, true);
    assert!(spent.caret_looks <= spent.full + spent.partial, "{} pieces of text for {} paints", spent.caret_looks, spent.full + spent.partial);
}
