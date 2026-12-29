//! What the caret of an editable element costs: nothing of a long document is
//! looked through for it when a frame is painted, and a page nobody writes in
//! pays nothing.
use super::tiled_base::{diff, present, stats, Dev, DEV1};
use super::*;

const PARAGRAPHS: usize = 20_000;

/// Thirty paints that scroll and thirty that change a color, over a long
/// editable document; `write`: with the caret in its middle, there.
fn cost(tab: u64, write: Option<&str>) -> super::super::worker::PaintStats {
    let text: String = (0..PARAGRAPHS).map(|n| if n == 10_001 { "<p><br>".to_string() } else { format!("<p>Paragraph {n} of a long text") }).collect();
    let focus = write.map_or(String::new(), |at| format!("e.focus();getSelection().collapse({at});"));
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
    println!("COST write={write:?} full={} partial={} area={} tiles={} skipped={}", spent.full, spent.partial, spent.partial_area, spent.tiles_rastered, spent.skipped);
    spent.caret_looks -= before.caret_looks;
    println!("COST write={write:?} caret_looks={}", spent.caret_looks);
    spent
}

#[test]
fn a_long_document_is_not_looked_through_for_the_caret() {
    assert_eq!(cost(37_301, None).caret_looks, 0);
    // Its paragraph has one piece of text. A color is a change: it is found again.
    // So has an empty one, whose line is looked at instead; before a paragraph is where it starts,
    // and behind all of them where the last one ends.
    for (tab, at) in [(37_302, "e.children[10000].firstChild,4"), (37_303, "e.children[10001],0"), (37_304, "e,10000"), (37_305, "e,e.childNodes.length")] {
        let spent = cost(tab, Some(at));
        let paints = spent.full + spent.partial;
        assert!(spent.caret_looks > 0 && spent.caret_looks <= 2 * paints, "{at}: {} lines and pieces of text for {paints} paints", spent.caret_looks);
    }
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
/// (No ring around the frame that has the focus: only the caret is to change.)
fn framed(field: &str, page: &str, frame: &str) -> String {
    let body = format!("<style>#i{{font:16px/20px monospace;color:red;outline:0;border:0;padding:0;background:none;resize:none}}</style><body style='margin:20px;font:16px/20px monospace;color:red'>{field}<ul id=l style='margin:200px 0 0;height:200px'></ul>");
    format!("<!doctype html><body style='margin:0;{page}'><iframe id=f style='border:0;outline:0;width:700px;height:500px;{frame}' srcdoc=\"{body}\"></iframe>")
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
    // By paint, as a busy machine may split a change in two: no page painted whole for the
    // caret, and no more pixels than its own box and one tile more.
    let each = |s: &super::super::worker::PaintStats| (s.partial_area / s.partial.max(1), s.tiles_rastered / s.partial.max(1));
    let (a, b) = (each(&without), each(&with));
    assert!(without.partial > 0 && with.partial > 0, "nothing was painted");
    assert!(with.full <= without.full + 1, "{} paints of the whole page, {} without the focus", with.full, without.full);
    assert!(b.0 <= a.0 + a.0 / 20 + 400 && b.1 <= a.1 + 1, "(pixels, tiles) of a paint: {b:?}, {a:?} without the focus");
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

/// The last frame that comes within `span`, with no message to the page.
fn last_within(rx: &Received, tab: u64, span: Duration) -> Option<Frame> {
    let until = Instant::now() + span;
    let mut last = None;
    while let Ok((_, id, msg)) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        if let (true, FromContent::Frame(f)) = (id == tab, msg) { last = Some(f); }
    }
    last
}

/// A focused text with one line in view and another far below. Its script moves the caret
/// later, with no message from the browser, after which a frame is sent whatever it shows.
fn caret_of_the_page(tab: u64, tiles: bool) {
    super::super::tiled::set_transport_test_override(Some(tiles));
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, "<!doctype html><body style='margin:20px;font:16px/20px monospace;color:red'><div id=i contenteditable style='outline:0'><p id=near>abcd</p><p id=far style='position:absolute;top:9000px'>far</p></div>\
<script>let n=0;const tint=()=>far.style.color='rgb('+(++n%200)+',0,200)',put=(e,k)=>{getSelection().collapse(e.firstChild,k);tint()},later=(e,k)=>{setTimeout(put,400,e,k)}</script>");
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
    h.send(ToContent::Eval("i.focus();put(near,1)".into()));
    if let Some(f) = settle(&h, &rx, tab) { last = f; }
    let first = caret_at(&present(&last, (0.0, 0.0), DEV1)).expect("a caret");
    let mut after = |js: &str| {
        h.send(ToContent::Eval(js.into()));
        if let Some(f) = last_within(&rx, tab, Duration::from_millis(1500)) { last = f; }
        caret_at(&present(&last, (0.0, 0.0), DEV1))
    };
    // (Nothing else changes with it.)
    let second = after("setTimeout(()=>getSelection().collapse(near.firstChild,2),400)").expect("a caret");
    assert!(second.0 > first.0 + 6 && second.0 < first.0 + 14, "tiles {tiles}: {first:?} to {second:?}");
    let third = after("later(near,3)").expect("a caret");
    assert!(third.0 > first.0 + 12, "tiles {tiles}: {first:?} to {third:?}");
    assert_eq!(after("later(far,1)"), None, "tiles {tiles}: it went out of view");
    assert_eq!(after("later(near,1)"), Some(first), "tiles {tiles}: it came back");
    // What nobody sees changes: the frame shown stays, with its caret.
    assert_eq!(after("window.t=setInterval(tint,40)"), Some(first), "tiles {tiles}");
    let before = stats(tab);
    let sent = last_within(&rx, tab, Duration::from_millis(1500));
    let spent = stats(tab);
    assert!(spent.unchanged + spent.skipped >= before.unchanged + before.skipped + 5, "tiles {tiles}: {before:?} to {spent:?}");
    assert!(sent.is_none(), "tiles {tiles}: the same frame was sent again");
    assert_eq!(after("clearInterval(t);setTimeout(()=>{i.blur();getSelection().removeAllRanges();tint()},400)"), None, "tiles {tiles}: no focus");
    super::super::tiled::set_transport_test_override(None);
}

#[test]
fn a_caret_a_script_moves_out_of_view_is_gone() {
    let _turn = super::tiled_base::SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    caret_of_the_page(37_331, false);
    caret_of_the_page(37_332, true);
}

#[test]
fn the_caret_in_a_frame_is_not_printed() {
    let (sink, rx) = sink();
    let tab = 37_341;
    let h = spawn(tab, &sink);
    load(&h, &in_a_frame("<input id=i value=abcd>"));
    let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
    let mut shown = || {
        if let Some(f) = settle(&h, &rx, tab) { last = f; }
        caret_at(&present(&last, (0.0, 0.0), DEV1))
    };
    let print = || {
        let path = std::env::temp_dir().join(format!("rh-caret-{}.pdf", std::process::id()));
        h.send(ToContent::PrintPdf(path.clone()));
        wait_for(&rx, tab, Duration::from_secs(60), |m| matches!(m, FromContent::Status(s) if s.contains("PDF"))).expect("printed");
        let pdf = std::fs::read(&path).expect("a PDF");
        let _ = std::fs::remove_file(&path);
        pdf
    };
    assert_eq!(shown(), None);
    let plain = print();
    h.send(ToContent::Eval("f.contentWindow.i.focus()".into()));
    let caret = shown();
    assert!(caret.is_some());
    assert!(print() == plain, "the caret is in the PDF");
    assert_eq!(shown(), caret, "it is on the screen after that");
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

/// The caret is seen to go with the keys, in the fields of a frame and in the page.
#[test]
fn the_keys_move_the_caret_in_the_picture() {
    let (sink, rx) = sink();
    for (tab, html, focus) in [
        (37_351, in_a_frame("<input id=i value=abcd>"), "f.contentWindow.i.focus()"),
        (37_352, in_a_frame("<textarea id=i>abcd</textarea>"), "f.contentWindow.i.focus()"),
        (37_353, in_a_frame("<div id=i contenteditable>abcd</div>"), "f.contentWindow.i.focus()"),
        (37_354, "<!doctype html><body style='margin:20px;font:16px/20px monospace;color:red'><div id=i contenteditable style='outline:0'>abcd</div>".to_string(), "i.focus()"),
    ] {
        let h = spawn(tab, &sink);
        load(&h, &html);
        let Some((_, FromContent::Frame(mut last))) = wait_for(&rx, tab, Duration::from_secs(60), is_frame) else { panic!("first frame") };
        // (The document of the frame may come after the first frame of the page.)
        if let Some(f) = settle(&h, &rx, tab) { last = f; }
        h.send(ToContent::Eval(focus.into()));
        let mut after = |key: &str| {
            for pressed in [true, false] {
                h.send(ToContent::Key(KeyInput { key: key.into(), code: key.into(), pressed, ..Default::default() }));
            }
            if let Some(f) = settle(&h, &rx, tab) { last = f; }
            caret_at(&present(&last, (0.0, 0.0), DEV1)).unwrap_or_else(|| panic!("{html}: no caret after {key}"))
        };
        let start = after("Home");
        let second = after("ArrowRight");
        assert!(second.0 > start.0 + 6 && second.0 < start.0 + 14 && second.1 == start.1, "{html}: {start:?} to {second:?}");
        let end = after("End");
        assert!(end.0 > second.0 + 18, "{html}: {second:?} to {end:?}");
        assert!(after("ArrowLeft").0 < end.0 - 6, "{html}");
        assert_eq!(after("ArrowUp"), start, "{html}");
    }
}
