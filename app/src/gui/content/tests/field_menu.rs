//! The menu of a text field under a long press, and the edits chosen in it.
use super::*;
use rabbithole_engine::field_menu::{FieldEdit, FieldMenu};

fn eval(h: &ContentHandle, rx: &Received, source: &str) -> String {
    h.send(ToContent::Eval(source.into()));
    let (_, message) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("content thread answers");
    let FromContent::EvalResult(result) = message else { unreachable!() };
    result.trim().trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// Fields placed at y 0, 40, 80... with `out()`: the events since the last call.
fn page(body: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, &format!("<!doctype html><body style='margin:0;font:16px/20px sans-serif'><style>body>*{{position:absolute;left:0;margin:0;width:200px;height:30px;border:0;padding:0}}</style>\
        <script>var L=[];function out(){{var s=L.join(' ');L=[];return s}}\
        for(const t of ['keydown','paste','cut','copy','beforeinput','input'])addEventListener(t,e=>L.push(t+(e.inputType?':'+e.inputType+(e.data==null?'':'='+e.data):'')),true)</script>{body}"));
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    h.send(ToContent::TestTouchCompat);
    (h, rx)
}

/// What the menu of a long press at `y` offers.
fn press(h: &ContentHandle, rx: &Received, x: f32, y: f32) -> Option<FieldMenu> {
    let mods = Modifiers::default();
    h.send(ToContent::PointerDown { x, y, button: 2, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x, y, button: 2, mods, inside: true });
    menu(rx)
}

fn menu(rx: &Received) -> Option<FieldMenu> {
    let (_, m) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::ContextMenu { .. })).expect("a menu");
    let FromContent::ContextMenu { field, .. } = m else { unreachable!() };
    field
}

fn offers(cut: bool, copy: bool, paste: bool, select_all: bool) -> Option<FieldMenu> {
    Some(FieldMenu { cut, copy, paste, select_all })
}

fn paste(h: &ContentHandle, text: &str) {
    h.send(ToContent::EditField(FieldEdit::Paste(text.into())));
}

fn copied(rx: &Received) -> String {
    let (_, m) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Clipboard(_))).expect("a copy");
    let FromContent::Clipboard(text) = m else { unreachable!() };
    text
}

const PASTED: &str = "paste beforeinput:insertFromPaste=new input:insertFromPaste=new";

#[test]
fn a_long_press_pastes_into_every_kind_of_field() {
    let (h, rx) = page("<input id=i style='top:0'><textarea id=t style='top:40px'>area</textarea><input id=p type=password value=secret style='top:80px'>\
        <input id=m type=email value=a@b. style='top:120px'><div id=c contenteditable style='top:160px'></div>");
    for (y, id, menu, value) in [(10.0, "i", offers(false, false, true, false), "new"), (50.0, "t", offers(false, false, true, true), "areanew"),
        (90.0, "p", offers(false, false, true, true), "secretnew"), (130.0, "m", offers(false, false, true, true), "a@b.new")] {
        assert_eq!(press(&h, &rx, 190.0, y), menu, "{id}");
        assert_eq!(eval(&h, &rx, "document.activeElement.id+out()"), id);
        paste(&h, "new");
        assert_eq!(eval(&h, &rx, &format!("out()+'|'+{id}.value")), format!("{PASTED}|{value}"), "{id}");
    }
    assert_eq!(press(&h, &rx, 20.0, 170.0), offers(false, false, true, false));
    paste(&h, "new");
    assert_eq!(eval(&h, &rx, "document.activeElement.id+' '+c.textContent"), "c new");
    assert_eq!(eval(&h, &rx, "out()"), "paste beforeinput:insertFromPaste input:insertFromPaste");
}

#[test]
fn the_paste_goes_where_the_finger_was_and_over_what_is_selected() {
    let (h, rx) = page("<input id=i value='one two' style='top:0'>");
    press(&h, &rx, 0.0, 10.0);
    paste(&h, "zero ");
    assert_eq!(eval(&h, &rx, "i.value"), "zero one two");
    eval(&h, &rx, "i.setSelectionRange(0,8)");
    // (The selection stays under a long press.)
    assert_eq!(press(&h, &rx, 190.0, 10.0), offers(true, true, true, true));
    paste(&h, "first");
    assert_eq!(eval(&h, &rx, "i.value+i.selectionStart"), "first two5");
    // One left in a field without the focus does not.
    eval(&h, &rx, "i.select();i.blur()");
    assert_eq!(press(&h, &rx, 190.0, 10.0), offers(false, false, true, true));
    paste(&h, "!");
    assert_eq!(eval(&h, &rx, "i.value"), "first two!");
}

#[test]
fn select_all_brings_the_menu_back_with_cut_and_copy() {
    let (h, rx) = page("<input id=i value='some text' style='top:0'><div id=c contenteditable style='top:40px'>rich</div><input id=p type=password value=secret style='top:80px'>");
    let choose = |edit| h.send(ToContent::EditField(edit));
    for (y, text, all) in [(10.0, "some text", false), (50.0, "rich", true)] {
        press(&h, &rx, 190.0, y);
        choose(FieldEdit::SelectAll);
        assert_eq!(menu(&rx), offers(true, true, true, all), "{text}");
        choose(FieldEdit::Copy);
        assert_eq!(copied(&rx), text);
        press(&h, &rx, 190.0, y);
        choose(FieldEdit::Cut);
        assert_eq!(copied(&rx), text);
    }
    assert_eq!(eval(&h, &rx, "i.value+c.textContent"), "");
    press(&h, &rx, 190.0, 90.0);
    choose(FieldEdit::SelectAll);
    assert_eq!(menu(&rx), offers(false, false, true, false));
    choose(FieldEdit::Copy);
    choose(FieldEdit::Cut);
    assert_eq!(eval(&h, &rx, "p.value"), "secret");
    assert!(wait_for(&rx, 1, Duration::from_millis(300), |m| matches!(m, FromContent::Clipboard(_))).is_none(), "a password is not copied");
}

#[test]
fn a_field_that_cannot_change_offers_no_paste() {
    let (h, rx) = page("<input id=r readonly value=fixed style='top:0'><input disabled style='top:40px'><input type=checkbox style='top:80px'><input type=range style='top:120px'><p style='top:160px'>text</p>");
    assert_eq!(press(&h, &rx, 20.0, 10.0), offers(false, false, false, true));
    paste(&h, "x");
    assert_eq!(eval(&h, &rx, "r.value"), "fixed");
    for y in [50.0, 90.0, 130.0, 170.0] {
        assert_eq!(press(&h, &rx, 8.0, y), None, "at {y}");
    }
}

#[test]
fn the_page_can_cancel_a_paste_and_another_field_never_gets_it() {
    let (h, rx) = page("<input id=i style='top:0'><input id=j style='top:40px'>");
    for (event, seen) in [("paste", "paste"), ("beforeinput", "paste beforeinput:insertFromPaste=x")] {
        eval(&h, &rx, &format!("i.addEventListener('{event}',e=>e.preventDefault(),{{once:true}});out()"));
        press(&h, &rx, 20.0, 10.0);
        paste(&h, "x");
        assert_eq!(eval(&h, &rx, "out()+'|'+i.value"), format!("{seen}|"), "{event}");
    }
    press(&h, &rx, 20.0, 10.0);
    eval(&h, &rx, "j.focus()");
    paste(&h, "x");
    // Nor one press two pastes, nor a page nobody pressed.
    press(&h, &rx, 20.0, 10.0);
    paste(&h, "y");
    paste(&h, "z");
    assert_eq!(eval(&h, &rx, "i.value+'|'+j.value"), "y|");
    eval(&h, &rx, "i.addEventListener('contextmenu',e=>e.preventDefault())");
    let mods = Modifiers::default();
    h.send(ToContent::PointerDown { x: 20.0, y: 10.0, button: 2, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x: 20.0, y: 10.0, button: 2, mods, inside: true });
    assert!(wait_for(&rx, 1, Duration::from_millis(300), |m| matches!(m, FromContent::ContextMenu { .. })).is_none(), "the page took the long press");
}

#[test]
fn a_field_in_a_frame_gets_the_paste() {
    let (h, rx) = page("<iframe id=f style='top:40px;height:200px' srcdoc=\"<body style='margin:0'><style>*{border:0;padding:0;font:16px/20px sans-serif}</style>\
        <input id=i value=ab style='display:block;width:150px;height:30px'><input id=m type=email value=a@ style='display:block;width:150px;height:30px'><div id=c contenteditable style='height:30px'></div>\
        <script>parent.F=[];for(const t of ['paste','beforeinput','input'])addEventListener(t,e=>parent.F.push(t))</script>\"></iframe><input id=o style='top:0'>");
    let deadline = Instant::now() + Duration::from_secs(20);
    while eval(&h, &rx, "typeof F") != "object" { assert!(Instant::now() < deadline, "the frame loads"); }
    for (y, id, menu, value) in [(50.0, "i.value", offers(false, false, true, true), "abnew"), (85.0, "m.value", offers(false, false, true, true), "a@new"),
        (110.0, "c.textContent", offers(false, false, true, false), "new")] {
        assert_eq!(press(&h, &rx, 140.0, y), menu, "{id}");
        paste(&h, "new");
        assert_eq!(eval(&h, &rx, &format!("f.contentWindow.{id}+' '+F.splice(0).join()")), format!("{value} paste,beforeinput,input"));
    }
    press(&h, &rx, 140.0, 50.0);
    h.send(ToContent::EditField(FieldEdit::SelectAll));
    assert_eq!(menu(&rx), offers(true, true, true, false));
    h.send(ToContent::EditField(FieldEdit::Cut));
    assert_eq!(copied(&rx), "abnew");
    assert_eq!(eval(&h, &rx, "f.contentWindow.i.value+o.value"), "");
}

#[test]
fn a_right_press_of_a_mouse_keeps_its_menu() {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, "<!doctype html><body style='margin:0'><input style='width:200px;height:30px'>");
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    assert_eq!(press(&h, &rx, 20.0, 10.0), None);
}
