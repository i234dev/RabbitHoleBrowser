//! What the embedder asks after every step of a page (does anything listen for the wheel, for
//! touches, for keys; where are the frames) answers with the page as it is, without reading all
//! its listeners or all its boxes when they are as before.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    // Every kept answer is compared with a fresh reading.
    static ON: std::sync::Once = std::sync::Once::new();
    ON.call_once(|| std::env::set_var("RH_VERIFY_LISTENERS", "1"));
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

/// Any wheel listener, a blocking one, any touch or pointer listener, a blocking one, any copy
/// listener. (The engine's own scripts listen for the first and the third in every page. A handler
/// in an attribute counts once it has been compiled; a wheel listener on the window is passive
/// unless it says otherwise; one in a frame belongs to the frame's page.)
fn answers(e: &Engine, p: &Page) -> String {
    let h = p.script.host.as_ref().unwrap();
    let (any, blocking) = e.wheel_listeners(p);
    let (touch_blocking, touch) = e.touch_listeners(p);
    format!("{} {} {} {} {}", any as u8, blocking as u8, touch as u8, touch_blocking as u8, h.any_listener_for("copy") as u8)
}

/// Listeners added, removed, spent, aborted, set as handlers and attributes, and lost with
/// `document.open`.
#[test]
fn the_answers_follow_every_change_of_the_listeners() {
    let (e, mut p) = load("<!doctype html><body><p id=a>a</p><p id=b>b</p><div id=c></div></body>");
    let _ = e.eval_in_page(&mut p, "var f = () => {}, g = () => {}, ac = new AbortController(), P = {passive: true}, a = document.getElementById('a'), b = document.getElementById('b'), c = document.getElementById('c'); 1");
    let base = answers(&e, &p);
    assert_eq!(base, "1 0 1 0 0");
    let mut wrong = Vec::new();
    for (js, want) in [
        ("a.addEventListener('wheel', f, P)", "1 0 1 0 0"),
        ("b.addEventListener('wheel', f)", "1 1 1 0 0"),
        ("b.removeEventListener('wheel', f)", "1 0 1 0 0"),
        ("a.removeEventListener('wheel', g)", "1 0 1 0 0"),
        ("a.removeEventListener('wheel', f)", "1 0 1 0 0"),
        ("a.addEventListener('wheel', f, {once: true})", "1 1 1 0 0"),
        ("a.dispatchEvent(new Event('wheel'))", "1 0 1 0 0"),
        // Removed by another listener, and by itself, while the event is dispatched.
        ("var h = () => b.removeEventListener('wheel', f); a.addEventListener('wheel', h, P); b.addEventListener('wheel', f)", "1 1 1 0 0"),
        ("a.dispatchEvent(new Event('wheel'))", "1 0 1 0 0"),
        ("a.removeEventListener('wheel', h); var own = e => a.removeEventListener('wheel', own); a.addEventListener('wheel', own)", "1 1 1 0 0"),
        ("a.dispatchEvent(new Event('wheel'))", "1 0 1 0 0"),
        ("a.addEventListener('touchmove', f, {signal: ac.signal})", "1 0 1 1 0"),
        ("ac.abort()", "1 0 1 0 0"),
        ("a.addEventListener('pointerdown', f)", "1 0 1 0 0"),
        ("a.addEventListener('touchstart', f, P)", "1 0 1 0 0"),
        ("b.ontouchstart = f", "1 0 1 1 0"),
        ("a.removeEventListener('pointerdown', f); a.removeEventListener('touchstart', f, P)", "1 0 1 1 0"),
        ("window.addEventListener('copy', f)", "1 0 1 1 1"),
        ("window.removeEventListener('copy', f)", "1 0 1 1 0"),
        ("c.setAttribute('oncopy', 'f()')", "1 0 1 1 0"),
        ("c.removeAttribute('oncopy')", "1 0 1 1 0"),
        ("b.ontouchstart = null", "1 0 1 1 0"),
        ("b.remove(); b = null", "1 0 1 1 0"),
        ("window.addEventListener('wheel', f, true)", "1 0 1 1 0"),
        ("window.removeEventListener('wheel', f)", "1 0 1 1 0"),
        ("window.removeEventListener('wheel', f, true)", "1 0 1 1 0"),
        ("document.addEventListener('wheel', f)", "1 0 1 1 0"),
        ("document.removeEventListener('wheel', f)", "1 0 1 1 0"),
        ("document.addEventListener('wheel', f, {passive: false})", "1 1 1 1 0"),
        ("document.removeEventListener('wheel', f)", "1 0 1 1 0"),
        ("var root = c.attachShadow({mode: 'open'}); root.innerHTML = '<b>s</b>'; root.firstChild.addEventListener('wheel', f)", "1 1 1 1 0"),
        ("root.firstChild.removeEventListener('wheel', f); root.addEventListener('wheel', f, P)", "1 0 1 1 0"),
        ("root.removeEventListener('wheel', f)", "1 0 1 1 0"),
        // A node taken into a frame's document and back keeps its listeners.
        ("a.addEventListener('wheel', f); var fr = document.body.appendChild(document.createElement('iframe'))", "1 1 1 1 0"),
        ("fr.contentDocument.body.appendChild(a)", "1 0 1 1 0"),
        ("document.body.appendChild(a)", "1 1 1 1 0"),
        ("a.removeEventListener('wheel', f)", "1 0 1 1 0"),
        ("document.open(); document.write('<p>new</p>'); document.close()", "0 0 1 1 0"),
    ] {
        let _ = e.eval_in_page(&mut p, &format!("{js}; 1"));
        let got = answers(&e, &p);
        if got != want { wrong.push(format!("after {js}: {got}, not {want}")); }
    }
    let _ = e.eval_in_page(&mut p, "document.addEventListener('made-up', () => {}); 1");
    assert!(p.script.host.as_ref().unwrap().any_listener_for("made-up"));
    assert!(wrong.is_empty(), "any wheel, blocking wheel, any touch, blocking touch, any copy:\n{}", wrong.join("\n"));
}

#[test]
fn a_page_whose_listeners_stay_is_not_read_again() {
    let (e, mut p) = load("<!doctype html><body><p id=a>0</p></body>");
    let _ = e.eval_in_page(&mut p, "for (let i = 0; i < 500; i++) document.body.appendChild(document.createElement('i')).addEventListener(i % 3 ? 'click' : 'wheel', () => {}); 1");
    let first = answers(&e, &p);
    let reads = |p: &Page| p.script.host.as_ref().unwrap().listener_table_reads();
    let before = reads(&p);
    for i in 0..20 {
        let _ = e.eval_in_page(&mut p, &format!("a.textContent = '{i}'; 1"));
        let _ = e.tick(&mut p);
        assert_eq!(answers(&e, &p), first);
    }
    assert_eq!(reads(&p), before, "the listeners of the whole page were read again");
    let _ = e.eval_in_page(&mut p, "a.addEventListener('touchstart', () => {}); 1");
    assert_ne!(answers(&e, &p), first);
    // (Nor when listeners come and go one by one; only the last touch listener leaving is looked for.)
    for i in 0..50 {
        let _ = e.eval_in_page(&mut p, &format!("var g{i} = () => {{}}; for (const t of ['click', 'load', 'wheel', 'x{i}']) a.addEventListener(t, g{i}, {{passive: {}}}); a.onkeydown = g{i}; 1", i % 2 == 0));
        assert!(p.script.host.as_ref().unwrap().any_listener_for(&format!("x{i}")) && p.script.host.as_ref().unwrap().any_blocking_listener_for("wheel"));
        let _ = e.eval_in_page(&mut p, &format!("for (const t of ['click', 'load', 'wheel', 'x{i}']) a.removeEventListener(t, g{i}); 1"));
        assert!(!p.script.host.as_ref().unwrap().any_listener_for(&format!("x{i}")) && p.script.host.as_ref().unwrap().any_listener_for("wheel"));
    }
    assert!(reads(&p) <= before + 1, "{} reads for listeners that come and go", reads(&p) - before);
}

fn scan(b: &rabbithole_engine::layout::LayoutBox, node: usize) -> Option<rabbithole_engine::gfx::Rect> {
    if b.node == Some(node) && b.pseudo.is_none() { return Some(b.content_rect); }
    b.children.iter().find_map(|c| scan(c, node))
}

/// Frames that are hidden, moved, scrolled, turned, taken out and put elsewhere.
#[test]
fn a_frame_is_found_after_every_change_of_its_place() {
    let (e, mut p) = load("<!doctype html><style>body{margin:0}</style><body><div id=one><iframe id=f srcdoc='x' style='width:40px;height:20px'></iframe></div>
        <div id=two style='height:90px;overflow:auto'><p id=in style='margin:0;height:400px'>two</p></div></body>");
    let mut wrong = Vec::new();
    for (js, has_box) in [
        ("f.style.marginTop = '33px'", true), ("one.style.display = 'none'", false), ("one.style.display = 'contents'", true), ("one.style.display = ''", true),
        ("f.style.position = 'fixed'", true), ("f.style.transform = 'rotate(9deg)'", true), ("f.style.position = 'static'", true),
        ("two.insertBefore(f, document.getElementById('in'))", true), ("two.scrollTop = 50", true), ("document.getElementById('in').appendChild(f)", true),
        ("f.remove()", false), ("one.appendChild(f)", true), ("f.outerHTML = '<iframe id=f style=\"width:70px\"></iframe>'", true), ("document.body.style.height = '3000px'; scrollTo(0, 200)", true),
    ] {
        let _ = e.eval_in_page(&mut p, &format!("var f = document.getElementById('f') || f, one = document.getElementById('one'), two = document.getElementById('two'); {js}; 1"));
        let _ = e.tick(&mut p);
        let node: usize = match p.doc.element_by_id("f") {
            Some(n) => n,
            None => { if has_box { wrong.push(format!("after {js}: no element")); } continue }
        };
        let (got, want) = (p.frame_content_rect(node), scan(&p.layout.root, node));
        if got != want || got.is_some() != has_box { wrong.push(format!("after {js}: {got:?}, in the whole tree {want:?}")); }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The box of a frame wherever its element is, and none when it has none.
#[test]
fn a_frame_is_found_wherever_its_box_is() {
    let f = |id: &str| format!("<iframe id={id} srcdoc='x' style='border:0;width:40px;height:20px'></iframe>");
    let html = format!(
        "<!doctype html><style>body{{margin:0}} .p::before{{content:'before'}} .p::after{{content:'after'}}</style><body>
         {}<div class=p>text {} text</div><div style='display:contents'><span>{}</span></div>
         <table><tr><td>cell<td>{}</table><div style='display:flex'><b>x</b>{}</div><div style='columns:2'><p>one<p>{}</div>
         <div style='position:fixed;top:300px'>{}</div><div style='position:absolute;left:200px;top:9px'><i>{}</i></div>
         <div style='transform:rotate(20deg)'>{}</div><div id=host>{}</div><div popover=manual id=pop>{}</div><dialog id=dlg>{}</dialog>
         <div style='display:none'>{}</div><div style='content-visibility:hidden'>{}</div>
         <script>host.attachShadow({{mode:'open'}}).innerHTML='<section><p>in</p><slot></slot></section>'; pop.showPopover(); dlg.showModal()</script></body>",
        f("plain"), f("inl"), f("contents"), f("cell"), f("flex"), f("col"), f("fixed"), f("abs"), f("turned"), f("slotted"), f("popped"), f("modal"), f("none"), f("skipped"));
    let (e, mut p) = load(&html);
    let _ = e.tick(&mut p);
    let mut wrong = Vec::new();
    for id in ["plain", "inl", "contents", "cell", "flex", "col", "fixed", "abs", "turned", "slotted", "popped", "modal", "none", "skipped"] {
        let node = p.doc.element_by_id(id).expect(id);
        let (got, want) = (p.frame_content_rect(node), scan(&p.layout.root, node));
        if got != want { wrong.push(format!("{id}: {got:?}, in the whole tree {want:?}")); }
        let should = id != "none" && id != "skipped";
        if want.is_some() != should { wrong.push(format!("{id}: box {want:?}, expected one: {should}")); }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
