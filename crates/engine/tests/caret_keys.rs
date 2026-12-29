//! The keys that move the caret, in the text of the page and of a frame.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

const NONE: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };
const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
const SHIFT: Modifiers = Modifiers { shift: true, ..NONE };
const ALT: Modifiers = Modifiers { alt: true, ..NONE };
const META: Modifiers = Modifiers { meta: true, ..NONE };

struct Field {
    e: Engine,
    p: Page,
    name: String,
}

/// `body` with its field `i` focused, in a page or in a frame of it.
fn open(body: &str, framed: bool) -> Field {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let body = format!("<style>body{{margin:0;font:16px/20px monospace}}p{{margin:0}}*{{outline:0}}#i{{font:16px/20px monospace;padding:0;border:0}}</style>{body}");
    let html = if framed { format!("<!doctype html><iframe id=f style='width:400px;height:300px;border:0' srcdoc=\"<!doctype html>{body}\"></iframe>") } else { format!("<!doctype html>{body}") };
    let mut p = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 300.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut field = Field { e, p, name: format!("{body} framed={framed}") };
    field.eval(if framed { "f.focus();window.w=f.contentWindow" } else { "window.w=window" });
    field.eval("window.d=w.document;window.i=d.getElementById('i');i.focus();\
        window.at=(n,o)=>{const t=d.createTreeWalker(i,4);let k;while(k=t.nextNode())if(k.data.startsWith(n)){d.getSelection().collapse(k,o);return}};\
        window.say=(n,o)=>(n.data??(n.id||n.nodeName))+':'+o");
    field
}

impl Field {
    fn eval(&mut self, js: &str) -> String {
        self.e.eval_in_page(&mut self.p, js).trim_matches(|c| c == '\'' || c == '"').to_string()
    }

    fn press(&mut self, key: &str, mods: Modifiers) {
        self.e.key_input(&mut self.p, key, key, true, mods);
        self.e.key_input(&mut self.p, key, key, false, mods);
    }

    /// The caret after each key, as the text it is in and the offset there.
    fn goes(&mut self, keys: &[(&str, Modifiers, &str)]) {
        for (n, (key, mods, to)) in keys.iter().enumerate() {
            self.press(key, *mods);
            let at = self.eval("{const s=d.getSelection();say(s.focusNode,s.focusOffset)}");
            assert_eq!(at, *to, "{}: {key} ({n})", self.name);
        }
    }

    /// A press on the field in the frame, `x` px from its left edge.
    fn click(&mut self, x: f32) {
        let at = self.eval("{const a=f.getBoundingClientRect(),b=i.getBoundingClientRect();(a.left+b.left)+'/'+(a.top+b.top)}");
        let (left, top) = at.split_once('/').unwrap();
        self.e.click_at(&mut self.p, left.parse::<f32>().unwrap() + x, top.parse::<f32>().unwrap() + 8.0, NONE);
    }

    /// The same in a control, as its selection.
    fn goes_in_control(&mut self, keys: &[(&str, Modifiers, &str)]) {
        for (key, mods, to) in keys {
            self.press(key, *mods);
            assert_eq!(self.eval("i.selectionStart+','+i.selectionEnd"), *to, "{}: {key}", self.name);
        }
    }

    fn caret(&mut self) -> (f32, f32) {
        let r = self.e.text_caret(&self.p).unwrap_or_else(|| panic!("{}: no caret", self.name)).1;
        (r.x, r.y)
    }
}

fn both(body: &str, start: &str, keys: &[(&str, Modifiers, &str)]) {
    for framed in [false, true] {
        let mut field = open(body, framed);
        field.eval(start);
        field.goes(keys);
    }
}

#[test]
fn left_and_right_go_by_letters_through_nested_editables() {
    both("<div id=i contenteditable><p>ab</p><p>c<b contenteditable>d\u{301}e</b></p></div>", "at('ab',0)", &[
        ("ArrowLeft", NONE, "ab:0"), ("ArrowRight", NONE, "ab:1"), ("ArrowRight", NONE, "ab:2"), ("ArrowRight", NONE, "c:0"), ("ArrowRight", NONE, "c:1"),
        // (A letter with its accent is one.)
        ("ArrowRight", NONE, "d\u{301}e:2"), ("ArrowRight", NONE, "d\u{301}e:3"), ("ArrowRight", NONE, "d\u{301}e:3"),
        ("ArrowLeft", NONE, "d\u{301}e:2"), ("ArrowLeft", NONE, "c:1"), ("ArrowLeft", NONE, "c:0"), ("ArrowLeft", NONE, "ab:2"),
    ]);
}

#[test]
fn things_in_the_text_are_crossed_in_one_step() {
    let body = "<div id=i contenteditable>a<canvas width=20 height=10></canvas><span contenteditable=false>@you</span>b</div>";
    both(body, "at('a',0)", &[
        ("ArrowRight", NONE, "a:1"), ("ArrowRight", NONE, "i:2"), ("ArrowRight", NONE, "b:0"), ("ArrowRight", NONE, "b:1"),
        ("ArrowLeft", NONE, "b:0"), ("ArrowLeft", NONE, "i:2"), ("ArrowLeft", NONE, "a:1"),
    ]);
    let mut field = open(body, false);
    field.eval("at('a',1)");
    let mut last = field.caret();
    for _ in 0..3 {
        field.press("ArrowRight", NONE);
        let now = field.caret();
        assert!(now.0 > last.0 + 5.0, "{last:?} to {now:?}");
        last = now;
    }
}

#[test]
fn empty_lines_take_the_caret() {
    both("<div id=i contenteditable>a<br><br>b<p><br></p></div>", "at('a',0)", &[
        ("ArrowRight", NONE, "a:1"), ("ArrowRight", NONE, "i:2"), ("ArrowRight", NONE, "b:0"), ("ArrowRight", NONE, "b:1"), ("ArrowRight", NONE, "P:0"),
        ("ArrowUp", NONE, "b:0"), ("ArrowUp", NONE, "i:2"), ("ArrowUp", NONE, "a:0"),
    ]);
    let mut field = open("<div id=i contenteditable>a<br><br>b</div>", false);
    field.eval("at('a',0)");
    let first = field.caret();
    field.press("ArrowDown", NONE);
    assert!((field.caret().1 - first.1 - 20.0).abs() < 6.0, "{first:?} to {:?}", field.caret());
    both("<div id=i contenteditable style='white-space:pre-wrap'>a\n\nb</div>", "at('a',0)", &[
        ("ArrowRight", NONE, "a\n\nb:1"), ("ArrowRight", NONE, "a\n\nb:2"), ("ArrowRight", NONE, "a\n\nb:3"), ("ArrowRight", NONE, "a\n\nb:4"),
        ("ArrowUp", NONE, "a\n\nb:2"), ("ArrowUp", NONE, "a\n\nb:1"),
    ]);
}

#[test]
fn up_and_down_keep_the_column() {
    both("<div id=i contenteditable><p>abcdef</p><p>gh</p><p>ijklmn</p></div>", "at('abcdef',5)", &[
        ("ArrowDown", NONE, "gh:2"), ("ArrowDown", NONE, "ijklmn:5"), ("ArrowDown", NONE, "ijklmn:6"),
        ("ArrowUp", NONE, "gh:2"), ("ArrowUp", NONE, "abcdef:5"), ("ArrowUp", NONE, "abcdef:0"),
        ("ArrowRight", NONE, "abcdef:1"), ("ArrowDown", NONE, "gh:1"), ("ArrowDown", NONE, "ijklmn:1"),
    ]);
}

#[test]
fn up_and_down_stay_in_the_column_of_a_table() {
    both("<table id=i contenteditable><tr><td>ab<td>cd<tr><td>ef<td>gh</table>", "at('cd',1)", &[
        ("ArrowDown", NONE, "gh:1"), ("ArrowUp", NONE, "cd:1"), ("ArrowRight", NONE, "cd:2"), ("ArrowRight", NONE, "ef:0"),
    ]);
}

#[test]
fn up_and_down_miss_no_line() {
    // What is further in, or narrower, is a line like the others.
    both("<div id=i contenteditable><p>intro</p><ul style='margin:16px 0;padding-left:40px'><li>uno</li></ul><p>after</p><blockquote style='margin:16px 90px'>dos</blockquote><p>last</p></div>", "at('intro',0)", &[
        ("ArrowDown", NONE, "uno:0"), ("ArrowDown", NONE, "after:0"), ("ArrowDown", NONE, "dos:0"), ("ArrowDown", NONE, "last:0"),
        ("ArrowUp", NONE, "dos:0"), ("ArrowUp", NONE, "after:0"), ("ArrowUp", NONE, "uno:0"), ("ArrowUp", NONE, "intro:0"),
    ]);
    // The next row is below a cell, not what its neighbour has left.
    both("<table id=i contenteditable cellspacing=0 cellpadding=0><tr><td style='vertical-align:top'>ab<td>cd<br>ef<br>gh<tr><td>kl<td>mn</table>", "at('ab',1)", &[
        ("ArrowDown", NONE, "kl:1"), ("ArrowUp", NONE, "ab:1"), ("ArrowRight", NONE, "ab:2"), ("ArrowRight", NONE, "cd:0"),
        ("ArrowDown", NONE, "ef:0"), ("ArrowDown", NONE, "gh:0"), ("ArrowDown", NONE, "mn:0"), ("ArrowUp", NONE, "gh:0"),
    ]);
}

#[test]
fn a_field_that_runs_to_the_left_shows_what_is_selected() {
    let hebrew = "\u{5d0}\u{5d1}\u{5d2}\u{5d3}";
    for framed in [false, true] {
        let mut f = open(&format!("<input id=i dir=rtl value='{hebrew}'>"), framed);
        f.eval("i.setSelectionRange(1,1)");
        let start = f.caret();
        f.goes_in_control(&[("ArrowLeft", SHIFT, "1,2"), ("ArrowLeft", SHIFT, "1,3")]);
        let end = f.caret();
        assert!(end.0 < start.0 - 4.0, "{}: {start:?} to {end:?}", f.name);
        let marks = f.e.field_marks(&f.p).unwrap();
        let [shown] = marks.selected[..] else { panic!("{}: {marks:?}", f.name) };
        assert!((shown.x - end.0).abs() < 1.5 && (shown.right() - start.0).abs() < 1.5, "{}: {marks:?}", f.name);
        // (Out of the selection by the side the key points at.)
        f.goes_in_control(&[("ArrowRight", NONE, "1,1"), ("ArrowRight", NONE, "0,0")]);
    }
    // Of text of both directions each piece shows by itself.
    let mut f = open(&format!("<input id=i value='ab {hebrew} cd'>"), false);
    f.eval("i.setSelectionRange(1,5)");
    let marks = f.e.field_marks(&f.p).unwrap();
    assert_eq!(marks.selected.len(), 2, "{marks:?}");
    assert!(marks.selected.iter().all(|r| r.w > 4.0), "{marks:?}");
}

#[test]
fn a_press_in_a_field_of_a_frame_places_the_caret() {
    for (field, typed) in [("<input id=i type=email value=abcd>", "abxcd"), ("<input id=i type=number value=1234>", "12734"), ("<input id=i value=abcd>", "abxcd"), ("<textarea id=i>abcd</textarea>", "abxcd")] {
        let mut f = open(field, true);
        // (Letters of 9.6 px: between the second and the third, then behind the last.)
        f.click(19.5);
        let key = if typed.contains('7') { "7" } else { "x" };
        f.press(key, NONE);
        assert_eq!(f.eval("i.value"), typed, "{field}");
        let mut f = open(field, true);
        f.click(70.0);
        f.press(key, NONE);
        assert!(f.eval("i.value").ends_with(key), "{field}: behind the text");
    }
}

#[test]
fn a_line_broken_inside_a_word_has_two_places_for_one_offset() {
    let mut field = open("<div id=i contenteditable style='width:50px;overflow-wrap:anywhere'>abcdefghijkl</div>", false);
    field.eval("at('abc',0)");
    let first = field.caret();
    let row = |field: &mut Field| { let now = field.caret(); ((now.1 - first.1) / 20.0).round() };
    for (key, offset, line) in [("ArrowDown", 5, 1.0), ("ArrowDown", 10, 2.0), ("End", 12, 2.0), ("Home", 10, 2.0), ("ArrowLeft", 9, 1.0), ("End", 10, 1.0), ("Home", 5, 1.0), ("ArrowUp", 0, 0.0), ("End", 5, 0.0)] {
        field.goes(&[(key, NONE, &format!("abcdefghijkl:{offset}"))]);
        assert_eq!(row(&mut field), line, "{key} to {offset}");
    }
}

#[test]
fn words_lines_paragraphs_and_the_whole_text() {
    let body = "<div id=i contenteditable><p>one two-three</p><p>four</p></div>";
    both(body, "at('one',0)", &[
        ("ArrowRight", CTRL, "one two-three:3"), ("ArrowRight", CTRL, "one two-three:7"), ("ArrowRight", CTRL, "one two-three:13"), ("ArrowRight", CTRL, "four:4"),
        ("ArrowLeft", CTRL, "four:0"), ("ArrowLeft", CTRL, "one two-three:8"), ("ArrowLeft", CTRL, "one two-three:4"),
        ("End", NONE, "one two-three:13"), ("Home", NONE, "one two-three:0"), ("End", CTRL, "four:4"), ("Home", CTRL, "one two-three:0"),
        ("ArrowDown", CTRL, "one two-three:13"), ("ArrowDown", CTRL, "four:4"), ("ArrowUp", CTRL, "four:0"), ("ArrowUp", CTRL, "one two-three:0"),
    ][..if cfg!(target_os = "macos") { 0 } else { 15 }]);
    // The keys of macOS, wherever this runs.
    let mut field = open(body, false);
    field.eval("at('one',0)");
    for (key, mods, to) in [
        ("ArrowRight", ALT, "one two-three:3"), ("ArrowRight", META, "one two-three:13"), ("ArrowLeft", ALT, "one two-three:8"), ("ArrowLeft", META, "one two-three:0"),
        ("ArrowDown", META, "four:4"), ("ArrowUp", ALT, "four:0"), ("ArrowUp", META, "one two-three:0"),
    ] {
        assert!(field.e.caret_key_of(&mut field.p, key, mods, true).is_some());
        assert_eq!(field.eval("{const s=d.getSelection();say(s.focusNode,s.focusOffset)}"), to, "{key}");
    }
}

#[test]
fn shift_selects_and_an_arrow_leaves_the_selection_by_its_end() {
    for framed in [false, true] {
        let mut field = open("<div id=i contenteditable><p>abcd</p><p>efgh</p></div>", framed);
        field.eval("at('abcd',1)");
        field.goes(&[("ArrowRight", SHIFT, "abcd:2"), ("ArrowRight", SHIFT, "abcd:3")]);
        assert_eq!(field.eval("d.getSelection().toString()"), "bc");
        field.goes(&[("ArrowLeft", NONE, "abcd:1"), ("ArrowDown", SHIFT, "efgh:1")]);
        assert_eq!(field.eval("d.getSelection().anchorOffset+d.getSelection().toString().replace(/\\s+/g,'')"), "1bcde");
        field.goes(&[("ArrowRight", NONE, "efgh:1"), ("Home", SHIFT, "efgh:0"), ("End", SHIFT, "efgh:4"), ("ArrowLeft", NONE, "efgh:1")]);
        assert_eq!(field.eval("d.getSelection().isCollapsed"), "true");
    }
}

#[test]
fn in_text_of_both_directions_an_arrow_goes_where_it_points() {
    for framed in [false, true] {
        let mut field = open("<div id=i contenteditable>ab \u{5d0}\u{5d1}\u{5d2} cd</div>", framed);
        field.eval("at('ab',0)");
        let mut last = field.caret();
        let mut steps = 0;
        while field.eval("d.getSelection().focusOffset") != "9" {
            field.press("ArrowRight", NONE);
            let now = field.caret();
            assert!(now.0 > last.0 + 1.0, "{} {steps}: {last:?} to {now:?}", field.name);
            (last, steps) = (now, steps + 1);
            assert!(steps < 12, "{}", field.name);
        }
        while steps > 0 {
            field.press("ArrowLeft", NONE);
            let now = field.caret();
            assert!(now.0 < last.0 - 1.0, "{} {steps}: {last:?} to {now:?}", field.name);
            (last, steps) = (now, steps - 1);
        }
        assert_eq!(field.eval("d.getSelection().focusOffset"), "0");
        // Both ends of the Hebrew are places of the caret.
        let ends = field.eval("{const r=d.createRange(),t=i.firstChild;r.setStart(t,3);r.setEnd(t,6);const b=r.getBoundingClientRect(),x=w===window?0:scrollX+f.getBoundingClientRect().left;(x+b.left)+'/'+(x+b.right)}");
        let ends: Vec<f32> = ends.split('/').map(|x| x.parse().unwrap()).collect();
        let mut seen = Vec::new();
        for _ in 0..10 { seen.push(field.caret().0); field.press("ArrowRight", NONE); }
        assert!(ends.iter().all(|end| seen.iter().any(|x| (x - end).abs() < 1.0)), "{}: {ends:?} in {seen:?}", field.name);
        // In a block that runs to the left the text goes on there.
        let mut field = open("<div id=i contenteditable dir=rtl><p>\u{5d0}\u{5d1}</p><p>\u{5d2}</p></div>", framed);
        field.eval("at('\u{5d0}',0)");
        // (It begins at the very edge of what shows.)
        let first = field.caret();
        field.goes(&[("ArrowLeft", NONE, "\u{5d0}\u{5d1}:1")]);
        assert!(field.caret().0 < first.0 - 1.0);
        field.goes(&[("ArrowLeft", NONE, "\u{5d0}\u{5d1}:2"), ("ArrowLeft", NONE, "\u{5d2}:0"), ("ArrowRight", NONE, "\u{5d0}\u{5d1}:2"), ("Home", NONE, "\u{5d0}\u{5d1}:0")]);
    }
}

#[test]
fn each_key_with_shift_selects_a_letter_where_the_direction_changes() {
    for text in ["ab \u{5d0}\u{5d1}\u{5d2} cd", "ab <b>\u{5d0}\u{5d1}\u{5d2}</b> cd"] {
        let mut f = open(&format!("<div id=i contenteditable>{text}</div>"), false);
        f.eval("at('ab',0)");
        for n in (1..=9).chain((0..9).rev()) {
            let key = if f.eval("d.getSelection().toString().length") < n.to_string() { "ArrowRight" } else { "ArrowLeft" };
            f.press(key, SHIFT);
            assert_eq!(f.eval("d.getSelection().toString().length"), n.to_string(), "{text}: {key}");
        }
    }
}

#[test]
fn a_caret_behind_the_last_block_is_at_its_end() {
    let mut f = open("<div id=i contenteditable><p>ab</p>\n<div><p>cd</p><p>efg</p></div>\n</div>", false);
    f.eval("at('efg',3)");
    let end = f.caret();
    f.eval("d.getSelection().selectAllChildren(i);d.getSelection().collapseToEnd()");
    assert_eq!(f.caret(), end);
    f.eval("at('ab',0)");
    let start = f.caret();
    f.eval("d.getSelection().collapse(i,0)");
    assert_eq!(f.caret(), start);
}

#[test]
fn a_press_whose_focus_a_listener_moves_leaves_the_caret_alone() {
    let mut f = open("<input id=i value=abcd><input id=o value=other>", true);
    f.eval("i.setSelectionRange(1,1);d.getElementById('o').focus();i.addEventListener('focus',()=>d.getElementById('o').focus())");
    f.click(19.5);
    assert_eq!(f.eval("d.activeElement.id+i.selectionStart"), "o1");
}

#[test]
fn the_page_scrolls_when_the_caret_can_go_no_further() {
    for field in ["<div id=i contenteditable>ab</div>", "<input id=i value=ab>", "<textarea id=i>ab</textarea>"] {
        let mut f = open(&format!("{field}<div style='height:3000px'></div>"), false);
        f.eval("i.setSelectionRange?i.setSelectionRange(0,0):at('ab',0)");
        let caret = |f: &mut Field| f.eval("i.setSelectionRange?i.selectionEnd:d.getSelection().focusOffset");
        f.press("Home", NONE);
        f.press("ArrowLeft", NONE);
        f.press("ArrowDown", NONE);
        assert_eq!((caret(&mut f).as_str(), f.p.page_scroll.1), ("2", 0.0), "{field}: to the end of the text");
        f.press("End", NONE);
        f.press("ArrowRight", NONE);
        assert_eq!(f.p.page_scroll.1, 0.0, "{field}");
        f.press("ArrowDown", NONE);
        assert_eq!((caret(&mut f).as_str(), f.p.page_scroll.1), ("2", 40.0), "{field}: then the page");
    }
}

#[test]
fn the_page_hears_of_it_and_may_refuse() {
    for framed in [false, true] {
        for (body, target) in [("<div id=i contenteditable>abcd</div>", "#document"), ("<input id=i value=abcd>", "INPUT"), ("<textarea id=i>abcd</textarea>", "TEXTAREA")] {
            let mut f = open(body, framed);
            f.eval("i.setSelectionRange?i.setSelectionRange(1,1):at('abcd',1)");
            f.e.settle_for_snapshot(&mut f.p, std::time::Duration::from_millis(100));
            f.eval("window.heard=[];d.addEventListener('selectionchange',e=>heard.push(e.target.nodeName));window.caret=()=>i.setSelectionRange?i.selectionStart+'-'+i.selectionEnd:d.getSelection().anchorOffset+'-'+d.getSelection().focusOffset");
            f.press("ArrowRight", NONE);
            assert_eq!(f.eval("caret()+heard"), format!("2-2{target}"), "{}", f.name);
            f.press("ArrowRight", SHIFT);
            assert_eq!(f.eval("caret()+heard.length"), "2-32", "{}", f.name);
            f.eval("d.addEventListener('keydown',e=>e.preventDefault())");
            f.press("ArrowRight", NONE);
            f.press("End", NONE);
            assert_eq!(f.eval("caret()+heard.length"), "2-32", "{}: refused", f.name);
        }
    }
}

#[test]
fn a_key_page_goes_as_far_as_what_shows_and_brings_it_into_view() {
    let lines: String = (0..60).map(|n| format!("<p>l{n}</p>")).collect();
    let mut f = open(&format!("<div id=i contenteditable style='height:140px;overflow:auto'>{lines}</div>"), true);
    f.eval("at('l0',1)");
    // (140 px less 40, in lines of 20.)
    f.goes(&[("PageDown", NONE, "l5:1"), ("PageDown", NONE, "l10:1")]);
    let top: f32 = f.eval("i.scrollTop").parse().unwrap();
    assert!((70.0..=220.0).contains(&top), "{top}");
    f.goes(&[("PageUp", NONE, "l5:1"), ("PageUp", NONE, "l0:1"), ("PageUp", NONE, "l0:0")]);
    let top: f32 = f.eval("i.scrollTop").parse().unwrap();
    assert!(top < 3.0, "{top}");
    let text = (0..60).map(|n| format!("l{n}")).collect::<Vec<_>>().join("\n");
    let mut f = open(&format!("<textarea id=i style='height:140px'>{text}</textarea>"), true);
    f.eval("i.setSelectionRange(1,1)");
    f.press("PageDown", NONE);
    assert_eq!(f.eval("i.value.slice(0,i.selectionEnd).split('\\n').pop()+'/'+(i.value.slice(0,i.selectionEnd).split('\\n').length-1)"), "l/5");
}

#[test]
fn the_controls_of_a_frame_move_like_those_of_the_page() {
    let mut f = open("<textarea id=i cols=30 rows=5>one two\nab\nthree 😀x</textarea>", true);
    let mut goes = |start: &str, keys: &[(&str, Modifiers, &str)]| {
        f.eval(start);
        for (key, mods, to) in keys {
            f.press(key, *mods);
            assert_eq!(f.eval("i.selectionStart+','+i.selectionEnd+i.selectionDirection[0]"), *to, "{key}");
        }
    };
    goes("i.setSelectionRange(6,6)", &[
        ("ArrowDown", NONE, "10,10n"), ("ArrowDown", NONE, "17,17n"), ("End", NONE, "20,20n"), ("ArrowLeft", NONE, "19,19n"), ("ArrowLeft", NONE, "17,17n"),
        ("Home", NONE, "11,11n"), ("ArrowUp", SHIFT, "8,11b"), ("ArrowRight", NONE, "11,11n"), ("ArrowRight", SHIFT, "11,12f"), ("ArrowLeft", NONE, "11,11n"),
    ]);
    if !cfg!(target_os = "macos") {
        goes("i.setSelectionRange(0,0)", &[("ArrowRight", CTRL, "4,4n"), ("End", CTRL, "20,20n"), ("Home", CTRL, "0,0n"), ("ArrowDown", CTRL, "7,7n"), ("ArrowDown", CTRL, "10,10n"), ("ArrowUp", CTRL, "8,8n")]);
    }
    // Typing goes where the caret is, also where scripts cannot see it.
    let mut f = open("<input id=i type=email value=ab>", true);
    for key in ["End", "ArrowLeft", "x", "Delete", "y", "Backspace"] { f.press(key, NONE); }
    assert_eq!(f.eval("i.value"), "ax");
}
