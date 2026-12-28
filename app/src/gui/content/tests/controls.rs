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
    wait_eval(&h, &rx, "L.join(' ')", "false focus:i i true select:i");
    assert_eq!(eval(&h, &rx, "gone.select();document.activeElement.id"), "i");
    assert_eq!(eval(&h, &rx, "b.focus();i.setSelectionRange(0,1);document.activeElement.id"), "b");
}

#[test]
fn a_script_reaches_the_system_clipboard_only_with_the_users_press() {
    let (h, rx) = page("<button id=b style='top:0;width:50px;height:30px'>b</button><textarea id=t style='top:40px'>typed</textarea>\
        <script>b.onclick=()=>navigator.clipboard.writeText('from a button').then(()=>L.push('done'))</script>");
    h.send(ToContent::Eval("navigator.clipboard.writeText('unasked')".into()));
    h.send(ToContent::Eval("document.execCommand('copy')".into()));
    click(&h, 20.0, 15.0);
    let copied = |rx: &Received| {
        let (_, message) = wait_for(rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Clipboard(_))).expect("a copy");
        let FromContent::Clipboard(text) = message else { unreachable!() };
        text
    };
    assert_eq!(copied(&rx), "from a button");
    wait_eval(&h, &rx, "out()", "done");
    // The user's own copy is told once.
    eval(&h, &rx, "t.focus();t.select()");
    for _ in 0..2 {
        h.send(ToContent::Key(KeyInput { key: "c".into(), mods: Modifiers { ctrl: true, ..Default::default() }, pressed: true, ..Default::default() }));
        assert_eq!(copied(&rx), "typed");
    }
    assert!(wait_for(&rx, 1, Duration::from_millis(500), |m| matches!(m, FromContent::Clipboard(_))).is_none(), "one message for one copy");
}

#[test]
fn copy_and_cut_say_whether_they_did_and_never_take_a_password() {
    let (h, rx) = page("<input id=i value=text style='top:0'><textarea id=t style='top:30px'>area</textarea><input id=p type=password value=secret style='top:110px'>\
        <button id=b style='top:140px;width:50px;height:30px'>b</button><script>\
        const run=(e,cmd,a,z)=>{e.focus();e.setSelectionRange(a,z);L.push(document.execCommand(cmd))};\
        b.onclick=()=>{for(const e of [i,t,p])for(const cmd of ['copy','cut'])run(e,cmd,1,1);\
        addEventListener('copy',e=>{e.clipboardData.setData('text/plain','given');e.preventDefault()},{once:true});run(i,'copy',1,1);\
        run(t,'cut',0,4);run(p,'copy',0,6);run(p,'cut',0,6);L.push('['+t.value+']'+p.value)}</script>");
    click(&h, 20.0, 155.0);
    // The page's last copies are those of the password: none of them comes.
    let (_, copied) = wait_for(&rx, 1, Duration::from_secs(20), |m| matches!(m, FromContent::Clipboard(_))).expect("the text area is cut");
    assert!(matches!(&copied, FromContent::Clipboard(text) if text == "area"), "{copied:?}");
    wait_eval(&h, &rx, "L.join(' ')", "false false false false false false true true false false []secret");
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

#[test]
fn a_slider_follows_the_pointer_and_the_keys() {
    let (h, rx) = page("<input id=r type=range min=0 max=10 value=5 style='top:0;width:216px;height:20px'>\
        <input id=off type=range disabled style='top:40px;width:216px;height:20px'>\
        <script>for(const t of ['input','change','click'])r.addEventListener(t,()=>L.push(t+':'+r.value))</script>");
    // The thumb is 16px: 8px in from each end is a limit.
    click(&h, 168.0, 10.0);
    wait_eval(&h, &rx, "out()+' '+document.activeElement.id", "input:8 change:8 click:8 r");
    let mods = Modifiers::default();
    h.send(ToContent::PointerDown { x: 168.0, y: 10.0, button: 0, mods, click_count: 1 });
    h.send(ToContent::PointerMove { x: 68.0, y: 60.0, mods });
    // (Moves that wait together are one move.)
    wait_eval(&h, &rx, "L.join(' ')", "input:3");
    h.send(ToContent::PointerMove { x: 500.0, y: 60.0, mods });
    h.send(ToContent::PointerUp { x: 500.0, y: 60.0, button: 0, mods, inside: true });
    wait_eval(&h, &rx, "out()", "input:3 input:10 change:10 click:10");
    for (name, value) in [("ArrowLeft", "9"), ("ArrowDown", "8"), ("ArrowUp", "9"), ("PageDown", "8"), ("Home", "0"), ("End", "10")] {
        key(&h, name);
        assert_eq!(eval(&h, &rx, "out()"), format!("input:{value} change:{value}"), "{name}");
    }
    key(&h, "ArrowRight");
    assert_eq!(eval(&h, &rx, "out()"), "");
    click(&h, 100.0, 50.0);
    assert_eq!(eval(&h, &rx, "off.value"), "50");
    assert_eq!(eval(&h, &rx, "r.dir='rtl';r.focus();'ok'"), "ok");
    key(&h, "ArrowRight");
    assert_eq!(eval(&h, &rx, "r.value"), "9");
    click(&h, 8.0, 10.0);
    wait_eval(&h, &rx, "r.value", "10");
}

#[test]
fn a_vertical_slider_follows_the_pointer_along_its_track_only() {
    let (h, rx) = page("<input id=v type=range min=0 max=100 step=10 style='top:0;writing-mode:vertical-lr;width:20px;height:216px'>\
        <input id=u type=range min=0 max=100 step=10 style='top:0;left:100px;writing-mode:vertical-lr;direction:rtl;width:20px;height:216px'>");
    let mods = Modifiers::default();
    // 50 is in the middle, which a move across leaves; the ends are 8px in.
    for (id, x, top, bottom) in [("v", 10.0, "0", "100"), ("u", 110.0, "100", "0")] {
        for (to, value) in [((x + 150.0, 108.0), "50"), ((x, 8.0), top), ((x, 208.0), bottom), ((x, 48.0), if top == "0" { "20" } else { "80" })] {
            eval(&h, &rx, &format!("{id}.value=50"));
            h.send(ToContent::PointerDown { x, y: 108.0, button: 0, mods, click_count: 1 });
            h.send(ToContent::PointerMove { x: to.0, y: to.1, mods });
            h.send(ToContent::PointerUp { x: to.0, y: to.1, button: 0, mods, inside: true });
            assert_eq!(eval(&h, &rx, &format!("{id}.value")), value, "{id} to {to:?}");
        }
    }
}

#[test]
fn arrows_step_numbers_choose_radios_and_tab_stops_once_per_group() {
    let (h, rx) = page("<input id=n type=number value=5 max=6 style='top:0;width:100px;height:30px'>\
        <div style='top:40px'><input type=radio name=g id=g1><input type=radio name=g id=g2><input type=radio name=g id=g3 disabled><input type=radio name=g id=g4></div>\
        <input id=after style='top:80px'>\
        <script>watch(n,'input change');for(const e of [g1,g2,g4])watch(e,'click input change')</script>");
    click(&h, 20.0, 15.0);
    for (name, seen) in [("ArrowUp", "input:n change:n|6"), ("ArrowUp", "|6"), ("ArrowDown", "input:n change:n|5")] {
        key(&h, name);
        assert_eq!(eval(&h, &rx, "out()+'|'+n.value"), seen, "{name}");
    }
    // Leaving the field reports nothing more.
    key(&h, "Tab");
    assert_eq!(eval(&h, &rx, "out()+'|'+document.activeElement.id"), "|g1");
    key(&h, "ArrowRight");
    assert_eq!(eval(&h, &rx, "out()+'|'+document.activeElement.id"), "click:g2 input:g2 change:g2|g2");
    key(&h, "ArrowDown");
    key(&h, "ArrowDown");
    assert_eq!(eval(&h, &rx, "document.activeElement.id+g1.checked"), "g1true");
    key(&h, "ArrowUp");
    assert_eq!(eval(&h, &rx, "document.activeElement.id+g4.checked"), "g4true");
    key(&h, "Tab");
    assert_eq!(eval(&h, &rx, "document.activeElement.id"), "after");
}

#[test]
fn a_closed_drop_down_chooses_by_typing_and_arrows() {
    let (h, rx) = page("<select id=s style='top:0'><option>apple<option>banana<option disabled>blueberry<option>cherry<option hidden>coconut<option label=Zeta>yy</select>\
        <script>watch(s,'input change')</script>");
    eval(&h, &rx, "s.focus()");
    for (name, value) in [("c", "cherry"), ("c", "coconut"), ("Home", "apple"), ("End", "yy")] {
        key(&h, name);
        assert_eq!(eval(&h, &rx, "out()+'|'+s.value"), format!("input:s change:s|{value}"), "{name}");
    }
    // macOS opens the list on an arrow.
    if !cfg!(target_os = "macos") {
        key(&h, "Home");
        key(&h, "ArrowDown");
        key(&h, "ArrowDown");
        assert_eq!(eval(&h, &rx, "s.value"), "cherry");
        key(&h, "ArrowUp");
        assert_eq!(eval(&h, &rx, "s.value"), "banana");
    }
}
