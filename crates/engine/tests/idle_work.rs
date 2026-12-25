//! What a settled page must not do again: scripts keep adding links and
//! scripts to `<head>` after load (a long chain of `rel=prefetch`), which
//! changes nothing on the screen.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.loader.load_images = false;
    let page = engine.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (engine, page)
}

fn tick(engine: &Engine, page: &mut Page) {
    let _ = engine.tick(page);
    engine.flush_display_list(page);
}

const CARDS: &str = "<div style='width:600px;height:200px;overflow:hidden;perspective:900px'>
    <div style='width:200px;height:180px;background:#48c;transform:rotateY(35deg)'>one</div></div>";

#[test]
fn a_prefetch_link_added_to_head_does_no_layout_and_paints_nothing() {
    let (engine, mut page) = load(&format!("<!doctype html><head><title>t</title></head><body>{CARDS}<p>text</p></body>"));
    for _ in 0..3 {
        tick(&engine, &mut page);
    }
    let _ = engine.paint_damage_since(&mut page, (0.0, 0.0));
    engine.mark_painted(&mut page, (0.0, 0.0));
    let before = page.incr.stats.clone();
    engine.eval_in_page(&mut page, "window.loads = 0; 1");
    for i in 0..5 {
        engine.eval_in_page(&mut page, &format!("{{ const l = document.createElement('link'); l.rel = 'prefetch'; l.as = ['script', 'style'][{i} % 2]; l.href = '/p{i}'; l.onload = () => loads++; document.head.appendChild(l) }} 1"));
        tick(&engine, &mut page);
        tick(&engine, &mut page);
        assert_eq!(engine.paint_damage_since(&mut page, (0.0, 0.0)), Some(Vec::new()), "link {i}");
    }
    assert_eq!(engine.eval_in_page(&mut page, "String(loads)"), "'5'", "each link's load event fired");
    let s = &page.incr.stats;
    assert_eq!((s.layout_full, s.layout_incremental, s.display_lists), (before.layout_full, before.layout_incremental, before.display_lists), "no layout and no display list");
    engine.check_incremental(&mut page).unwrap();
}

/// What a head shows when a sheet displays it still follows its changes.
#[test]
fn a_displayed_head_is_laid_out() {
    let (engine, mut page) = load("<!doctype html><head><style>head, head style { display: block }</style></head><body style='margin:0'><p id=t>text</p></body>");
    let top = |engine: &Engine, page: &mut Page| engine.eval_in_page(page, "String(document.getElementById('t').getBoundingClientRect().top)");
    let before = top(&engine, &mut page);
    engine.eval_in_page(&mut page, "document.head.appendChild(document.createElement('style')).textContent = 'b{}'; 1");
    tick(&engine, &mut page);
    assert_ne!(top(&engine, &mut page), before);
    engine.check_incremental(&mut page).unwrap();
    // Hidden and shown again.
    engine.eval_in_page(&mut page, "document.head.style.display = 'none'; document.head.appendChild(document.createElement('style')).textContent = 'i{}'; 1");
    tick(&engine, &mut page);
    assert_eq!(top(&engine, &mut page), "'16'");
    engine.check_incremental(&mut page).unwrap();
}

/// Lazy images and animated sections of closed menus are observed by the
/// hundred: checking them must not compute the styles around them.
#[test]
fn observed_elements_in_a_closed_menu_cost_no_styles() {
    let items: String = (0..40).map(|i| format!("<li><div><a class=t>i{i}</a></div></li>")).collect();
    let (engine, mut page) = load(&format!(
        "<!doctype html><style>#menu {{ display: none }} #skip {{ content-visibility: hidden }}</style>
        <body><div id=menu><section><ul>{items}</ul></section></div><div id=skip><p class=t>s</p></div><p class=t id=seen>x</p></body>"
    ));
    engine.eval_in_page(&mut page, "window.log = {}; window.n = 0;
        const io = new IntersectionObserver(l => { for (const e of l) { n++; log[e.target.id || e.target.tagName] = e.isIntersecting } });
        for (const e of document.querySelectorAll('.t')) io.observe(e); 1");
    let before = page.incr.unrendered_styles();
    for _ in 0..4 {
        tick(&engine, &mut page);
        let _ = engine.update_rendering(&mut page);
    }
    let _ = engine.tick(&mut page);
    assert_eq!(engine.eval_in_page(&mut page, "JSON.stringify([n, log.A, log.P, log.seen])"), "'[42,false,false,true]'", "every target was reported");
    assert_eq!(page.incr.unrendered_styles(), before, "styles of unrendered elements computed");
}

/// Observers measure their targets again when boxes or styles may have
/// changed, not after every change of the document.
#[test]
fn observers_do_not_measure_again_when_nothing_moved() {
    let (engine, mut page) = load(
        "<!doctype html><style>#box.on { width: 30px } #box { width: 50px; height: 20px } #far { margin-top: 3000px }</style>
        <body><div id=box>b</div><p id=far>f</p></body>",
    );
    engine.eval_in_page(&mut page, "window.reads = 0; window.log = [];
        const own = box.getClientRects; box.getClientRects = function () { reads++; return own.call(this) };
        new IntersectionObserver(l => { for (const e of l) log.push('i' + e.target.id + e.isIntersecting) }).observe(box);
        new IntersectionObserver(l => { for (const e of l) log.push('i' + e.target.id + e.isIntersecting) }).observe(far);
        new ResizeObserver(l => { for (const e of l) log.push('r' + e.contentRect.width) }).observe(box); 1");
    let frame = |page: &mut Page| {
        std::thread::sleep(std::time::Duration::from_millis(18));
        tick(&engine, page);
        let _ = engine.update_rendering(page);
        engine.flush_display_list(page);
    };
    let read = |page: &mut Page, js: &str| engine.eval_in_page(page, js);
    for _ in 0..4 {
        frame(&mut page);
    }
    let reads = read(&mut page, "String(reads)");
    for js in ["document.head.appendChild(document.createElement('link')).rel = 'prefetch'", "box.setAttribute('data-n', Math.random())", "document.head.appendChild(document.createElement('meta'))"] {
        read(&mut page, &format!("{js}; 1"));
        frame(&mut page);
        assert_eq!(read(&mut page, "String(reads)"), reads, "measured again after {js}");
    }
    // A style, a layout or a tree change still reaches them.
    let expect = |page: &mut Page, js: &str, want: &str| {
        read(page, &format!("log.length = 0; {js}; 1"));
        for _ in 0..3 {
            frame(page);
        }
        assert_eq!(engine.eval_in_page(page, "log.sort().join()"), format!("'{want}'"), "after {js}");
    };
    expect(&mut page, "box.className = 'on'", "r30");
    expect(&mut page, "box.style.width = '70px'", "r70");
    expect(&mut page, "box.style.transform = 'translateY(5000px)'", "iboxfalse");
    expect(&mut page, "box.style.transform = ''", "iboxtrue");
    expect(&mut page, "far.style.marginTop = '0'", "ifartrue");
    expect(&mut page, "const s = document.createElement('style'); s.textContent = '#far { display: none }'; document.head.appendChild(s)", "ifarfalse");
    expect(&mut page, "box.remove()", "iboxfalse,r0");
}
