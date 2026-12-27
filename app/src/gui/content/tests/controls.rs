//! Controls operated with the pointer and the keyboard, through the content thread.
use super::*;

fn key(h: &ContentHandle, value: &str) {
    let text = (value.chars().count() == 1).then(|| value.to_string());
    for pressed in [true, false] {
        h.send(ToContent::Key(KeyInput { key: value.into(), text: text.clone().filter(|_| pressed), pressed, ..Default::default() }));
    }
}

fn click(h: &ContentHandle, x: f32, y: f32) {
    let mods = Modifiers::default();
    h.send(ToContent::PointerMove { x, y, mods });
    h.send(ToContent::PointerDown { x, y, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerUp { x, y, button: 0, mods, inside: true });
}

fn eval(h: &ContentHandle, rx: &Received, source: &str) -> String {
    h.send(ToContent::Eval(source.into()));
    let (_, message) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::EvalResult(_))).expect("content thread answers");
    let FromContent::EvalResult(result) = message else { unreachable!() };
    result.trim().trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// A page of absolutely placed controls, with `out()`: the events seen since the last call.
fn page(body: &str) -> (ContentHandle, Received) {
    let (sink, rx) = sink();
    let h = spawn(1, &sink);
    load(&h, &format!("<!doctype html><body style='margin:0;font:16px/20px sans-serif'><style>body>*{{position:absolute;left:0;margin:0}}</style>\
        <script>var L=[];function out(){{var s=L.join(' ');L=[];return s}}\
        function watch(e,t){{for(const n of t.split(' '))e.addEventListener(n,()=>L.push(n+':'+(e.id||e.tagName)))}}</script>{body}"));
    wait_for(&rx, 1, Duration::from_secs(20), is_frame).expect("first frame");
    (h, rx)
}

const FOCUSED: &str = "document.activeElement.id";

#[test]
fn escape_keeps_the_focus_and_the_value() {
    let (h, rx) = page("<input id=a style='top:0;width:200px;height:30px'><textarea id=t style='top:40px;width:200px;height:30px'></textarea>\
        <button id=b style='top:80px;width:50px;height:30px'>b</button>\
        <script>for(const e of [a,t,b])watch(e,'blur change keydown')</script>");
    for (y, id) in [(15.0, "a"), (55.0, "t"), (95.0, "b")] {
        click(&h, 20.0, y);
        eval(&h, &rx, "out()");
        key(&h, "Escape");
        assert_eq!(eval(&h, &rx, "out()"), format!("keydown:{id}"), "{id}");
        assert_eq!(eval(&h, &rx, FOCUSED), id);
    }
    click(&h, 20.0, 15.0);
    key(&h, "x");
    key(&h, "Escape");
    key(&h, "y");
    assert_eq!(eval(&h, &rx, "a.value"), "xy");
}

#[test]
fn escape_clears_a_search_field_before_it_closes_its_dialog() {
    let (h, rx) = page("<dialog id=d><input id=s type=search></dialog>\
        <script>d.showModal();watch(s,'input search change');watch(d,'close')</script>");
    key(&h, "a");
    eval(&h, &rx, "s.focus();out()");
    key(&h, "Escape");
    assert_eq!(eval(&h, &rx, "out()+'|'+s.value+'|'+d.open"), "input:s search:s||true");
    key(&h, "Escape");
    wait_eval(&h, &rx, "d.open", "false");
}

#[test]
fn select_focuses_the_field_so_a_copy_button_copies() {
    let (h, rx) = page("<input id=i value='the link' style='top:0'><input id=gone disabled value=x style='top:40px'>\
        <button id=b style='top:80px;width:50px;height:30px'>b</button><script>watch(i,'focus select');\
        b.onclick=()=>{L.push(document.execCommand('copy'));i.select();L.push(document.activeElement.id);L.push(document.execCommand('copy'))}</script>");
    click(&h, 20.0, 95.0);
    let (_, copied) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Clipboard(_))).expect("the button copies");
    assert!(matches!(copied, FromContent::Clipboard(text) if text == "the link"));
    wait_eval(&h, &rx, "L.join(' ')", "true focus:i i true select:i");
    assert_eq!(eval(&h, &rx, "gone.select();document.activeElement.id"), "i");
    assert_eq!(eval(&h, &rx, "b.focus();i.setSelectionRange(0,1);document.activeElement.id"), "b");
}

fn wait_eval(h: &ContentHandle, rx: &Received, source: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let got = eval(h, rx, source);
        if got == expected {
            return;
        }
        assert!(Instant::now() < deadline, "{source}: {got}, not {expected}");
    }
}
