//! What the caret of an editable element costs: nothing of a long document is
//! looked through for it when a frame is painted, and a page nobody writes in
//! pays nothing.
use super::tiled_base::{present, stats, DEV1};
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

/// Where the caret is in the pixels of an 800 px wide view: left, top, height.
/// (The text is red on white: only the caret has less red. Between two pixels it shows in both.)
fn caret_at(px: &[u32]) -> Option<(usize, usize, usize)> {
    let at: Vec<(usize, usize)> = px.iter().enumerate().filter(|(_, p)| (**p >> 16) & 0xff < 0xf0).map(|(n, _)| (n % 800, n / 800)).collect();
    let x = at.iter().map(|p| p.0).min()?;
    let (top, bottom) = (at[0].1, at[at.len() - 1].1);
    assert!(at.iter().all(|p| p.0 <= x + 1), "more than a caret: {at:?}");
    Some((x, top, bottom + 1 - top))
}

/// A list beside a text field, in a frame of the page.
fn in_a_frame(field: &str) -> String {
    let body = format!("<style>#i{{font:16px/20px monospace;color:red;outline:0;border:0;padding:0}}</style><body style='margin:20px;font:16px/20px monospace;color:red'>{field}<ul id=l style='margin:200px 0 0;height:200px'></ul>");
    format!("<!doctype html><body style='margin:0'><iframe id=f style='border:0;width:700px;height:500px' srcdoc=\"{body}\"></iframe>")
}

/// A thousand items put in and taken out of the list, forty at a time.
fn change_a_list(tab: u64, focus: bool) -> (Vec<bool>, super::super::worker::PaintStats) {
    rabbithole_engine::tiles::set_test_override(Some(true));
    super::super::tiled::set_transport_test_override(Some(true));
    let (sink, rx) = sink_raw();
    let h = spawn(tab, &sink);
    load(&h, &in_a_frame("<input id=i value=ab>"));
    wait_for(&rx, tab, Duration::from_secs(60), is_frame).expect("first frame");
    settle(&h, &rx, tab);
    if focus { h.send(ToContent::Eval("f.contentWindow.i.focus()".into())); }
    settle(&h, &rx, tab);
    let before = stats(tab);
    let mut tiled = Vec::new();
    for n in 0..25 {
        h.send(ToContent::Eval(format!("{{const l=f.contentWindow.l;l.textContent='';for(let k=0;k<40;k++){{const e=l.ownerDocument.createElement('li');e.textContent={n}+' '+k;l.prepend(e);if(k>5)l.lastChild.remove()}}}}")));
        tiled.push(settle(&h, &rx, tab).is_some_and(|f| f.tiles.is_some()));
    }
    let mut spent = stats(tab);
    spent.full -= before.full;
    spent.partial -= before.partial;
    spent.partial_area -= before.partial_area;
    spent.tiles_rastered -= before.tiles_rastered;
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    println!("COST focus={focus} full={} partial={} area={} tiles={}", spent.full, spent.partial, spent.partial_area, spent.tiles_rastered);
    (tiled, spent)
}

#[test]
fn changes_beside_a_focused_field_cost_what_they_do_without_it() {
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let (plain, without) = change_a_list(37_311, false);
    let (tiled, with) = change_a_list(37_312, true);
    assert!(plain.iter().all(|t| *t), "without the focus: {plain:?}");
    assert!(tiled.iter().all(|t| *t), "with the focus: {tiled:?}");
    assert_eq!((with.full, with.partial_area, with.tiles_rastered), (without.full, without.partial_area, without.tiles_rastered));
}

#[test]
fn the_caret_in_a_frame_shows_and_moves_with_its_text() {
    let (sink, rx) = sink();
    for (tab, field, select) in [
        (37_321, "<input id=i value=abcd>", "w.i.setSelectionRange(N,N)"),
        (37_322, "<textarea id=i>abcd</textarea>", "w.i.setSelectionRange(N,N)"),
        (37_323, "<div id=i contenteditable>abcd</div>", "w.getSelection().collapse(w.i.firstChild,N)"),
    ] {
        let h = spawn(tab, &sink);
        load(&h, &in_a_frame(field));
        let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
        let mut after = |js: &str| {
            h.send(ToContent::Eval(format!("{{const w=f.contentWindow;{js}}}")));
            if let Some(f) = settle(&h, &rx, tab) { last = f; }
            caret_at(&present(&last, (0.0, 0.0), DEV1))
        };
        assert_eq!(after(""), None, "{field}");
        let select = |n: usize| select.replace('N', &n.to_string());
        let first = after(&format!("w.i.focus();{}", select(1))).expect(field);
        assert!(first.2 >= 10, "{field}: {first:?}");
        // The caret alone moves: from the first letter to the third.
        let third = after(&select(3)).expect(field);
        assert!(third.0 > first.0 + 12 && third.1 == first.1, "{field}: {first:?} to {third:?}");
        // Something else changes, and it stays.
        assert_eq!(after("w.l.innerHTML='<li>one<li>two'"), Some(third), "{field}");
        // Its text moves, and it goes along.
        assert_eq!(after("w.document.body.style.paddingTop='50px'"), Some((third.0, third.1 + 50, third.2)), "{field}");
        assert_eq!(after("w.i.blur()"), None, "{field}");
    }
}

#[test]
fn the_caret_of_the_page_itself_follows_the_selection() {
    let (sink, rx) = sink();
    let tab = 37_331;
    let h = spawn(tab, &sink);
    load(&h, "<!doctype html><body style='margin:20px;font:16px/20px monospace;color:red'><div id=i contenteditable style='outline:0'>abcd</div><b id=far style='position:absolute;top:9000px'>far</b>");
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
    let mut after = |js: &str| {
        h.send(ToContent::Eval(js.into()));
        if let Some(f) = settle(&h, &rx, tab) { last = f; }
        caret_at(&present(&last, (0.0, 0.0), DEV1))
    };
    let first = after("i.focus();getSelection().collapse(i.firstChild,1)").expect("a caret");
    // What nobody sees changes: the frame shown stays, with its caret.
    let before = stats(tab);
    for n in 0..10 { assert_eq!(after(&format!("far.style.color='rgb({n},0,200)'")), Some(first)); }
    let spent = stats(tab);
    assert!(spent.unchanged + spent.skipped >= before.unchanged + before.skipped + 5, "{before:?} to {spent:?}");
    let third = after("getSelection().collapse(i.firstChild,3)").expect("a caret");
    assert!(third.0 > first.0 + 12, "{first:?} to {third:?}");
    assert_eq!(after("i.blur();getSelection().removeAllRanges()"), None);
}
