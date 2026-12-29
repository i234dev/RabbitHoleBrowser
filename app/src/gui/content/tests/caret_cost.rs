//! What the caret of an editable element costs: nothing of a long document is
//! looked through for it when a frame is painted, and a page nobody writes in
//! pays nothing.
use super::tiled_base::{diff, present, stats, Dev, DEV1};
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
fn in_a_frame(field: &str) -> String { framed(field, "", "") }

/// The same with more style for the page and for the frame, which shows the page under it.
fn framed(field: &str, page: &str, frame: &str) -> String {
    let body = format!("<style>#i{{font:16px/20px monospace;color:red;outline:0;border:0;padding:0;background:none}}</style><body style='margin:20px;font:16px/20px monospace;color:red'>{field}<ul id=l style='margin:200px 0 0;height:200px'></ul>");
    format!("<!doctype html><body style='margin:0;{page}'><iframe id=f style='border:0;width:700px;height:500px;{frame}' srcdoc=\"{body}\"></iframe>")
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

/// The view of `html` after it loads and after each of `steps`, each with a frame of its own.
fn seen(tab: u64, html: &str, dev: Dev, steps: &[String]) -> Vec<Vec<u32>> {
    let (sink, rx) = sink();
    let h = ContentHandle::spawn(tab, 1, config(ViewSize::new(dev.0, dev.1, dev.2)), sink.clone());
    h.send(ToContent::SetActive(true));
    load(&h, html);
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
    if let Some(f) = settle(&h, &rx, tab) { last = f; }
    let mut shots = vec![present(&last, (0.0, 0.0), dev)];
    for js in steps {
        h.send(ToContent::Eval(format!("{{const w=f.contentWindow;{js}}}")));
        if let Some(f) = settle(&h, &rx, tab) { last = f; }
        shots.push(present(&last, (0.0, 0.0), dev));
    }
    shots
}

/// After each step the page shows what one just loaded shows that takes all
/// the steps so far at once: nothing is left of a caret that was elsewhere.
fn leaves_no_trace(tab: u64, name: &str, html: &str, dev: Dev, steps: &[&str]) -> Vec<Vec<u32>> {
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    rabbithole_engine::tiles::set_test_override(Some(true));
    super::super::tiled::set_transport_test_override(Some(true));
    let each: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
    let shots = seen(tab, html, dev, &each);
    for n in 1..=steps.len() {
        let fresh = seen(tab + n as u64, html, dev, &[steps[..n].join(";")]).pop().unwrap();
        assert!(shots[n] == fresh, "{name}: step {n}, {}: {}", steps[n - 1], diff(&shots[n], &fresh, dev.0));
    }
    rabbithole_engine::tiles::set_test_override(None);
    super::super::tiled::set_transport_test_override(None);
    shots
}

/// The box of the pixels `is` holds for: left, top, width, height, and how many they are.
fn box_of(px: &[u32], width: u32, is: impl Fn(u32) -> bool) -> Option<(u32, u32, u32, u32, u32)> {
    let at: Vec<(u32, u32)> = px.iter().enumerate().filter(|(_, p)| is(**p & 0xff_ffff)).map(|(n, _)| (n as u32 % width, n as u32 / width)).collect();
    let (x0, x1) = (at.iter().map(|p| p.0).min()?, at.iter().map(|p| p.0).max()?);
    let (y0, y1) = (at.first()?.1, at.last()?.1);
    Some((x0, y0, x1 + 1 - x0, y1 + 1 - y0, at.len() as u32))
}

/// The caret in the picture of a frame drawn at its size: a whole box of its color.
fn whole_caret(px: &[u32], dev: Dev, name: &str) -> (u32, u32, u32, u32) {
    let (x, y, w, h, n) = box_of(px, dev.0, |p| p == 0x20_21_24).unwrap_or_else(|| panic!("{name}: no caret"));
    assert_eq!(n, w * h, "{name}: the caret is not whole");
    assert_eq!(w, dev.2.round() as u32, "{name}: its width");
    assert!(h as f32 >= 10.0 * dev.2 && h as f32 <= 24.0 * dev.2, "{name}: {h} px high");
    (x, y, w, h)
}

/// (The first letter, the third, what is under it changes, a translucent color over that, and away.)
const WALK: [&str; 6] = ["w.i.focus();w.i.setSelectionRange(1,1)", "w.i.setSelectionRange(3,3)", "w.i.style.background='rgba(0,200,0,.3)'",
    "w.i.setSelectionRange(1,1)", "w.i.style.background='none'", "w.i.blur()"];

#[test]
fn a_caret_over_the_page_under_a_frame_leaves_it_as_it_was() {
    const UNDER: &str = "background:repeating-linear-gradient(45deg,#fd4 0 7px,#4cf 7px 19px,#8e6 19px 24px)";
    for (tab, frame) in [(37_400, ""), (37_410, "background:#ffe"), (37_420, "background:#ffe;border-radius:12px"), (37_430, "opacity:.99")] {
        let name = format!("a frame with {frame:?}");
        let shots = leaves_no_trace(tab, &name, &framed("<input id=i value=abcd>", UNDER, frame), DEV1, &WALK);
        if frame != "opacity:.99" {
            let (first, third) = (whole_caret(&shots[1], DEV1, &name), whole_caret(&shots[2], DEV1, &name));
            assert!(third.0 > first.0 + 12 && third.1 == first.1, "{name}: {first:?} to {third:?}");
        }
        assert!(shots[0] != shots[1]);
        assert!(shots[0] == shots[6], "{name}: {}", diff(&shots[0], &shots[6], DEV1.0));
    }
}

#[test]
fn the_caret_in_a_frame_is_whole_at_a_fractional_scale() {
    for (tab, dev) in [(37_440, (1000, 750, 1.25)), (37_450, (1080, 1800, 2.625))] {
        let name = format!("scale {}", dev.2);
        let shots = leaves_no_trace(tab, &name, &in_a_frame("<input id=i value=abcd>"), dev, &WALK);
        let (first, third) = (whole_caret(&shots[1], dev, &name), whole_caret(&shots[2], dev, &name));
        assert!(third.0 as f32 > first.0 as f32 + 12.0 * dev.2 && (third.1, third.3) == (first.1, first.3), "{name}: {first:?} to {third:?}");
        assert_eq!(whole_caret(&shots[3], dev, &name), third);
        assert_eq!(whole_caret(&shots[5], dev, &name), first);
        assert!(shots[0] == shots[6], "{name}: {}", diff(&shots[0], &shots[6], dev.0));
    }
}

#[test]
fn the_caret_goes_where_its_frame_is_drawn() {
    // (The text is red and the page white: only the caret has less red.)
    let caret = |px: &[u32], name: &str| box_of(px, DEV1.0, |p| p >> 16 < 0xc0).unwrap_or_else(|| panic!("{name}: no caret"));
    let near = |a: u32, b: f32| (a as f32 - b).abs() <= 2.0;
    let html = |frame: &str| framed("<input id=i value=abcd>", "", &format!("transform-origin:0 0;{frame}"));
    let plain = leaves_no_trace(37_460, "plain", &html(""), DEV1, &WALK);
    let zoomed = leaves_no_trace(37_470, "scaled", &html("transform:translate(30px,40px) scale(1.5)"), DEV1, &WALK);
    for n in [1, 2] {
        let (a, b) = (caret(&plain[n], "plain"), caret(&zoomed[n], "scaled"));
        assert!(near(b.0, 30.0 + 1.5 * a.0 as f32) && near(b.1, 40.0 + 1.5 * a.1 as f32) && near(b.3, 1.5 * a.3 as f32) && b.2 <= 4, "step {n}: {a:?} to {b:?}");
    }
    assert!(zoomed[0] == zoomed[6], "scaled: {}", diff(&zoomed[0], &zoomed[6], DEV1.0));
    // The frame moves with the caret in it.
    let moved = leaves_no_trace(37_480, "moving", &html(""), DEV1, &["w.i.focus();w.i.setSelectionRange(3,3)", "f.style.transform='translate(60px,30px)'",
        "f.style.transform='translate(20px,70px)'", "f.style.transform='none';f.style.marginLeft='40px'", "w.i.blur()"]);
    let at: Vec<_> = moved[1..5].iter().map(|px| caret(px, "moving")).collect();
    for (n, by) in [(1, (60, 30)), (2, (20, 70)), (3, (40, 0))] {
        assert_eq!((at[n].0, at[n].1, at[n].3), (at[0].0 + by.0, at[0].1 + by.1, at[0].3), "move {n}: {at:?}");
    }
}
