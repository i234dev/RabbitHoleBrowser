//! An on-screen keyboard writes in a page: the text, and the events in the
//! order Chrome on Android sends them for the same edits.

use rabbithole_engine::ime::{Capitals, EnterKey, ImeEdit, TextInput, TextKind};
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const LOG: &str = "<script>window.log=[];const val=e=>(e.value??e.textContent??'')+(e.selectionStart!=null?'@'+e.selectionStart+(e.selectionEnd!=e.selectionStart?'-'+e.selectionEnd:''):'');
for(const [t,n] of Object.entries({keydown:'kd',keyup:'ku',keypress:'kp',compositionstart:'CS',compositionupdate:'CU',compositionend:'CE',beforeinput:'bi',input:'in',change:'ch',focusin:'fo'}))
addEventListener(t,e=>log.push(n+':'+(e.key!==undefined?e.keyCode:(e.inputType||'')+(e.data!=null?'<'+e.data+'>':''))+(e.isComposing?'~':'')+(t=='beforeinput'&&!e.cancelable?'!':'')+'['+val(e.target)+']'),true);
window.out=()=>log.splice(0).join(' ')</script>";

fn open(body: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let html = format!("<!doctype html><html><body>{LOG}{body}</body></html>");
    let mut p = e.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while p.frames_loading() && std::time::Instant::now() < deadline {
        e.tick(&mut p);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    (e, p)
}

fn eval(e: &Engine, p: &mut Page, js: &str) -> String {
    e.eval_in_page(p, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn compose(e: &Engine, p: &mut Page, text: &str) { e.ime_edit(p, &ImeEdit::Compose { text: text.into(), caret: 1 }); }
fn commit(e: &Engine, p: &mut Page, text: &str) { e.ime_edit(p, &ImeEdit::Commit { text: text.into(), caret: 1 }); }
fn told(e: &Engine, p: &Page) -> TextInput { e.text_field(p).expect("a field").1 }

#[test]
fn a_word_is_composed_and_finished_as_in_chrome() {
    let (e, mut p) = open("<input id=i>");
    eval(&e, &mut p, "i.focus();out()");
    compose(&e, &mut p, "H");
    assert_eq!(eval(&e, &mut p, "out()"), "kd:229[@0] CS:<>[@0] CU:<H>[@0] bi:insertCompositionText<H>~![@0] in:insertCompositionText<H>~[H@1] ku:229~[H@1]");
    assert!(told(&e, &p).composing);
    compose(&e, &mut p, "Ho");
    assert_eq!(eval(&e, &mut p, "out()"), "kd:229~[H@1] CU:<Ho>[H@1] bi:insertCompositionText<Ho>~![H@1] in:insertCompositionText<Ho>~[Ho@2] ku:229~[Ho@2]");
    e.ime_edit(&mut p, &ImeEdit::Finish);
    commit(&e, &mut p, " ");
    assert_eq!(eval(&e, &mut p, "out()"), "CE:<Ho>[Ho@2] kd:229[Ho@2] bi:insertText< >[Ho@2] in:insertText< >[Ho @3] ku:229[Ho @3]");
    // A suggestion takes the place of the word.
    compose(&e, &mut p, "abc");
    eval(&e, &mut p, "out()");
    commit(&e, &mut p, "Acceso");
    assert_eq!(eval(&e, &mut p, "out()"), "kd:229~[Ho abc@6] CU:<Acceso>[Ho abc@6] bi:insertCompositionText<Acceso>~![Ho abc@6] in:insertCompositionText<Acceso>~[Ho Acceso@9] CE:<Acceso>[Ho Acceso@9] ku:229[Ho Acceso@9]");
    // Deleting the only letter ends the word.
    compose(&e, &mut p, "ñ");
    eval(&e, &mut p, "out()");
    compose(&e, &mut p, "");
    assert_eq!(eval(&e, &mut p, "out()"), "kd:229~[Ho Accesoñ@10] CU:<>[Ho Accesoñ@10] bi:insertCompositionText~![Ho Accesoñ@10] in:insertCompositionText~[Ho Acceso@9] CE:<>[Ho Acceso@9] ku:229[Ho Acceso@9]");
    assert!(!told(&e, &p).composing);
}

#[test]
fn a_written_word_is_composed_again_and_deleted() {
    for field in ["<textarea id=i>one two 😀</textarea>", "<div id=i contenteditable>one two 😀</div>"] {
        let (e, mut p) = open(field);
        eval(&e, &mut p, "i.focus();i.setSelectionRange?i.setSelectionRange(10,10):getSelection().collapse(i.firstChild,10);out()");
        assert_eq!(told(&e, &p).before, "one two 😀");
        e.ime_edit(&mut p, &ImeEdit::Delete { before: 3, after: 0 });
        assert_eq!(eval(&e, &mut p, "(i.value??i.textContent)"), "one two", "{field}");
        assert_eq!(eval(&e, &mut p, "log.map(x=>x.split('[')[0]).join(' ')"), "kd:229 bi:deleteContentBackward in:deleteContentBackward ku:229");
        eval(&e, &mut p, "out()");
        e.ime_edit(&mut p, &ImeEdit::Recompose { start: -3, end: 0 });
        assert_eq!(eval(&e, &mut p, "log.map(x=>x.split('[')[0]).join(' ')"), "CS:<> CU:<two>");
        commit(&e, &mut p, "three");
        assert_eq!(eval(&e, &mut p, "(i.value??i.textContent)"), "one three", "{field}");
        e.ime_edit(&mut p, &ImeEdit::Select { start: -9, end: -6 });
        assert_eq!(told(&e, &p).selected, "one");
        commit(&e, &mut p, "x");
        assert_eq!(eval(&e, &mut p, "(i.value??i.textContent)"), "x three", "{field}");
        e.ime_edit(&mut p, &ImeEdit::Compose { text: "yz".into(), caret: 0 });
        assert_eq!((told(&e, &p).before.as_str(), told(&e, &p).after.as_str()), ("x", "yz three"));
    }
}

#[test]
fn a_page_that_rewrites_the_value_ends_the_word() {
    let (e, mut p) = open("<input id=i><script>i.oninput=()=>{i.value=i.value.toUpperCase()}</script>");
    eval(&e, &mut p, "i.focus();out()");
    for letter in ["h", "o", "l"] {
        compose(&e, &mut p, letter);
        assert!(!told(&e, &p).composing, "{letter}");
    }
    assert_eq!(eval(&e, &mut p, "i.value"), "HOL");
    assert!(!eval(&e, &mut p, "out()").contains("CE"));
    // One that writes what is there already does not.
    let (e, mut p) = open("<input id=i><script>i.oninput=()=>{const v=i.value;i.value=v}</script>");
    eval(&e, &mut p, "i.focus()");
    compose(&e, &mut p, "h");
    compose(&e, &mut p, "ho");
    assert_eq!(eval(&e, &mut p, "i.value"), "ho");
}

#[test]
fn a_composed_word_may_pass_the_limit_until_it_ends() {
    let (e, mut p) = open("<input id=i maxlength=3>");
    eval(&e, &mut p, "i.focus()");
    compose(&e, &mut p, "abcde");
    assert_eq!(eval(&e, &mut p, "i.value"), "abcde");
    e.ime_edit(&mut p, &ImeEdit::Finish);
    assert_eq!(eval(&e, &mut p, "i.value"), "abc");
    commit(&e, &mut p, "x");
    assert_eq!(eval(&e, &mut p, "i.value"), "abc");
}

#[test]
fn a_script_moves_the_focus_in_the_middle_of_a_word() {
    let (e, mut p) = open("<input id=i><input id=j><script>j.oninput=()=>{if(j.value.length==3)i.focus()}</script>");
    eval(&e, &mut p, "j.focus();out()");
    compose(&e, &mut p, "Ab");
    eval(&e, &mut p, "out()");
    compose(&e, &mut p, "Abc");
    let seen = eval(&e, &mut p, "out()");
    assert!(seen.contains("in:insertCompositionText<Abc>~[Abc@3] CE:<Abc>[Abc@3]"), "{seen}");
    assert!(seen.ends_with("fo:[@0] ku:229[@0]"), "{seen}");
    compose(&e, &mut p, "d");
    assert_eq!(eval(&e, &mut p, "i.value+' '+j.value"), "d Abc");
    for event in ["keydown", "beforeinput", "compositionupdate"] {
        let (e, mut p) = open(&format!("<input id=i><input id=j><script>j.addEventListener('{event}',()=>i.focus())</script>"));
        eval(&e, &mut p, "j.focus()");
        compose(&e, &mut p, "a");
        assert_eq!(eval(&e, &mut p, "i.value+j.value"), "", "{event}: nobody gets it");
    }
}

#[test]
fn a_page_can_refuse_text_but_not_a_word_being_composed() {
    let (e, mut p) = open("<input id=i><script>i.addEventListener('beforeinput',e=>e.preventDefault())</script>");
    eval(&e, &mut p, "i.focus()");
    commit(&e, &mut p, "x");
    assert_eq!(eval(&e, &mut p, "i.value"), "");
    compose(&e, &mut p, "y");
    assert_eq!(eval(&e, &mut p, "i.value"), "y");
}

#[test]
fn an_editable_element_keeps_its_markup() {
    let (e, mut p) = open("<div id=c contenteditable>a <b id=b>wor</b> z</div>");
    eval(&e, &mut p, "c.focus();getSelection().collapse(b.firstChild,3)");
    e.ime_edit(&mut p, &ImeEdit::Recompose { start: -3, end: 0 });
    for word in ["word", "words"] { compose(&e, &mut p, word); }
    commit(&e, &mut p, "worker");
    assert_eq!(eval(&e, &mut p, "c.innerHTML"), "a <b id=\"b\">worker</b> z");
    // Past the start of its text the structure is deleted.
    let (e, mut p) = open("<div id=c contenteditable><p>one</p><p id=q>two</p></div>");
    eval(&e, &mut p, "c.focus();getSelection().collapse(q.firstChild,0)");
    e.ime_edit(&mut p, &ImeEdit::Delete { before: 1, after: 0 });
    assert_eq!(eval(&e, &mut p, "c.textContent+c.children.length"), "onetwo1");
    let (e, mut p) = open("<div id=c contenteditable></div>");
    eval(&e, &mut p, "c.focus()");
    compose(&e, &mut p, "h");
    compose(&e, &mut p, "hi");
    commit(&e, &mut p, "hi");
    commit(&e, &mut p, " ");
    commit(&e, &mut p, "you");
    assert_eq!(eval(&e, &mut p, "c.textContent.replace(/\\u00a0/g,' ')"), "hi you");
}

#[test]
fn a_field_in_a_frame_and_a_document_in_design_mode_are_written_in() {
    let (e, mut p) = open("<iframe id=f srcdoc=\"<input id=i enterkeyhint=send>\"></iframe>");
    eval(&e, &mut p, "f.contentWindow.i.focus()");
    assert_eq!(told(&e, &p).enter, EnterKey::Send);
    compose(&e, &mut p, "ho");
    commit(&e, &mut p, "hola");
    assert_eq!(eval(&e, &mut p, "f.contentWindow.i.value"), "hola");
    assert!(e.text_caret(&p).is_some());
    let (e, mut p) = open("<p id=t>text</p><script>document.designMode='on'</script>");
    eval(&e, &mut p, "getSelection().collapse(t.firstChild,4)");
    commit(&e, &mut p, "s");
    assert_eq!(eval(&e, &mut p, "t.textContent"), "texts");
}

#[test]
fn the_keyboard_is_told_what_the_field_takes() {
    let (e, mut p) = open("<form><input id=t><input id=p type=password value=secret><input id=e type=email value=a@b><input id=n inputmode=numeric><input id=o inputmode=none><input id=r readonly>\
        <input id=s type=search><textarea id=a autocapitalize=words spellcheck=false autocorrect=off></textarea></form><div id=c contenteditable>x</div><button id=b>b</button><input id=k type=checkbox>");
    let mut of = |id: &str| { eval(&e, &mut p, &format!("{id}.focus()")); e.text_field(&p).map(|f| f.1) };
    let t = of("t").unwrap();
    assert_eq!((t.kind, t.enter, t.capitals, t.correct, t.suggest, t.multiline), (TextKind::Text, EnterKey::Next, Capitals::Sentences, true, true, false));
    let secret = of("p").unwrap();
    assert_eq!((secret.kind, secret.suggest, secret.correct, secret.capitals), (TextKind::Password, false, false, Capitals::Off));
    assert_eq!((secret.before.as_str(), secret.after.as_str(), secret.selected.as_str()), ("", "", ""), "a password is not told");
    let mail = of("e").unwrap();
    assert_eq!((mail.kind, mail.capitals), (TextKind::Email, Capitals::Off));
    assert_eq!(of("n").unwrap().kind, TextKind::Number);
    assert_eq!(of("o").unwrap().kind, TextKind::NoKeyboard);
    assert!(of("r").unwrap().readonly);
    assert_eq!(of("s").unwrap().enter, EnterKey::Search);
    let a = of("a").unwrap();
    assert_eq!((a.multiline, a.enter, a.capitals, a.suggest, a.correct), (true, EnterKey::NewLine, Capitals::Words, false, false));
    assert!(of("c").unwrap().multiline);
    assert!(of("b").is_none() && of("k").is_none());
    eval(&e, &mut p, "a.value='x'.repeat(1000);a.focus();a.setSelectionRange(500,500)");
    let a = told(&e, &p);
    assert_eq!((a.before.len(), a.after.len(), a.whole), (256, 256, (false, false)));
    eval(&e, &mut p, "t.focus()");
    e.ime_edit(&mut p, &ImeEdit::NextField);
    assert_eq!(eval(&e, &mut p, "document.activeElement.id"), "p");
}

#[test]
fn the_caret_is_found_in_the_lines_of_its_text() {
    // (Debug builds compare what is found with a look through the whole layout.)
    for (html, at) in [
        ("<div id=c contenteditable>ab <b>cd <i id=t>ef gh</i></b> ij</div>", "t.firstChild,2"),
        ("<div id=c contenteditable><style>p::first-letter{font-size:40px}</style><p id=t>first letter</p></div>", "t.firstChild,3"),
        ("<div id=c contenteditable style='columns:2;height:40px;font:16px/20px sans-serif'><p id=t>one<br>two<br>three<br>four</p></div>", "t.lastChild,2"),
        ("<div id=c contenteditable><span id=t>out<div>in</div>after</span></div>", "t.lastChild,2"),
        ("<div id=c contenteditable>x<table><tr><td id=t>cell</table></div>", "t.firstChild,2"),
        ("<div id=c contenteditable style='display:flex'><i style='display:contents' id=t>item</i></div>", "t.firstChild,2"),
    ] {
        let (e, mut p) = open(html);
        eval(&e, &mut p, &format!("c.focus();getSelection().collapse({at})"));
        let caret = e.text_caret(&p).expect(html).1;
        eval(&e, &mut p, &format!("window.r=document.createRange();r.setStart({at}-1);r.setEnd({at});window.q=r.getBoundingClientRect()"));
        let right: f32 = eval(&e, &mut p, "q.right").parse().unwrap();
        let top: f32 = eval(&e, &mut p, "q.top").parse().unwrap();
        assert!((caret.x - right).abs() < 1.0 && (caret.y - top).abs() < 1.0, "{html}: {caret:?}, not {right},{top}");
        // Known until something moves it.
        let looks = p.incr.caret_looks.get();
        for _ in 0..5 { e.text_caret(&p); }
        assert_eq!(p.incr.caret_looks.get(), looks);
        eval(&e, &mut p, "c.style.position='relative';c.style.left='50px'");
        assert!((e.text_caret(&p).unwrap().1.x - caret.x - 50.0).abs() < 1.0, "{html}: it moves with the page");
    }
}

#[test]
fn the_word_being_composed_is_underlined() {
    for field in ["<input id=i style='font:16px/20px monospace'>", "<textarea id=i style='font:16px/20px monospace'></textarea>", "<div id=i contenteditable style='font:16px/20px monospace'></div>",
        "<iframe id=f srcdoc=\"<body style='margin:30px'><input id=i style='font:16px/20px monospace'>\"></iframe><script>onload=()=>{window.i=f.contentWindow.i}</script>"] {
        let (e, mut p) = open(field);
        eval(&e, &mut p, "i.focus()");
        commit(&e, &mut p, "ab ");
        assert!(e.field_marks(&p).unwrap().composed.is_empty());
        compose(&e, &mut p, "word");
        let marks = e.field_marks(&p).unwrap();
        let ([line], Some(caret)) = (&marks.composed[..], marks.caret) else { panic!("{field}: {marks:?}") };
        assert!((line.right() - caret.x).abs() < 3.0 && line.w > 30.0 && line.w < 45.0, "{field}: {marks:?}");
        assert!(line.y > caret.y && line.y <= caret.bottom() + 1.0, "{field}: {marks:?}");
        e.ime_edit(&mut p, &ImeEdit::Finish);
        assert!(e.field_marks(&p).unwrap().composed.is_empty());
    }
}

#[test]
fn a_caret_moved_by_a_script_is_painted_at_its_two_places() {
    use rabbithole_engine::gfx::Color;
    // (What is edited, the script that starts to edit it, and the text the caret is in; `d` is the
    // document, `r` moves the caret.)
    for (body, start, text) in [
        ("<div id=i contenteditable>abcd</div>", "d.getElementById('i').focus()", "d.getElementById('i').firstChild"),
        ("<div id=o contenteditable><p>one <b id=i contenteditable>abcd</b> two</p></div>", "d.getElementById('o').focus()", "d.getElementById('i').firstChild"),
        ("<div contenteditable>one <span contenteditable=false>two <b id=i contenteditable>abcd</b></span></div>", "d.getElementById('i').focus()", "d.getElementById('i').firstChild"),
        ("<p id=i>abcd</p>", "d.designMode='on'", "d.getElementById('i').firstChild"),
    ] {
        for framed in [false, true] {
            let style = "<style>*{outline:0}body{margin:20px;font:16px/20px monospace}</style>";
            let html = if framed { format!("<iframe id=f style='width:300px;height:200px' srcdoc=\"{style}{body}\"></iframe>") } else { format!("{style}{body}") };
            let (mut e, mut p) = open(&html);
            e.frame_caret = Some(Color::BLACK);
            let name = format!("{body} framed={framed}");
            let doc = if framed { "f.focus();window.d=f.contentDocument" } else { "window.d=document" };
            eval(&e, &mut p, &format!("{doc};{start};window.r=n=>d.getSelection().collapse({text},n);r(1)"));
            e.present(&mut p);
            // (Until nothing of the start is left to paint.)
            for _ in 0..5 {
                e.eval_with_outcome(&mut p, "0");
                e.present(&mut p);
            }
            let first = e.text_caret(&p).expect(&name).1;
            assert!(!e.eval_with_outcome(&mut p, "0").1.relayout, "{name}: a paint at rest");
            for n in [3, 2, 4] {
                let (rasters, px) = (p.incr.frame_rasters, p.incr.frame_raster_px);
                assert!(e.eval_with_outcome(&mut p, &format!("r({n})")).1.relayout, "{name}: no paint for the caret at {n}");
                e.present(&mut p);
                let at = e.text_caret(&p).expect(&name).1;
                assert!(at.x > first.x + 6.0 * (n - 1) as f32 && at.y == first.y, "{name}: {first:?} to {at:?} at {n}");
                let px = p.incr.frame_raster_px - px;
                if framed { assert!(px >= 20 && px <= 60, "{name}: {px} pixels painted again at {n}"); }
                assert!(!e.eval_with_outcome(&mut p, &format!("r({n})")).1.relayout, "{name}: a paint for a caret that stays");
                e.present(&mut p);
                assert_eq!(p.incr.frame_rasters - rasters, framed as u64, "{name}: rasters of the frame at {n}");
            }
        }
    }
}
