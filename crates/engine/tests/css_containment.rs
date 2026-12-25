//! CSS Containment 2/3: size containment, `content-visibility` and the
//! events and animations that depend on them.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const SIZES: &str = "[...document.querySelectorAll('.t')].map(t => t.offsetWidth + 'x' + t.offsetHeight).join(' ')";

#[test]
fn a_size_contained_grid_keeps_the_size_of_its_explicit_tracks() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { display: inline-grid; contain: size; grid: 50px / 100px; vertical-align: top } i { width: 300px; height: 70px }</style>\
         <div class=t></div><div class=t><i></i></div><div class=t style='grid: auto / auto'><i></i></div>\
         <div class=t style='width: min-content; grid: minmax(40px, 60px) / minmax(50px, 100px)'><i></i></div>\
         <div class=t style='display: grid; width: 200px; grid: 20px 30px / 100px; padding: 2px'><i></i></div>",
    );
    assert_eq!(eval(&e, &mut page, SIZES), "100x50 100x50 0x0 50x60 204x54");
}

#[test]
fn inline_size_containment_applies_to_replaced_elements_in_every_writing_mode() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { contain: inline-size; border: 0; vertical-align: top }</style>\
         <div><canvas class=t></canvas><object class=t data=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='100' height='100'/%3E\"></object></div>\
         <div style='writing-mode: vertical-rl'><canvas class=t></canvas><iframe class=t></iframe></div>",
    );
    assert_eq!(eval(&e, &mut page, SIZES), "0x150 0x100 300x0 300x0");
}

#[test]
fn content_visibility_animates_as_visible_next_to_hidden() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t');\
        const at = (from, to, ms) => { const a = t.animate({contentVisibility: [from, to]}, {duration: 100, fill: 'both'}); a.pause(); a.currentTime = ms;\
          const v = getComputedStyle(t).contentVisibility; a.cancel(); return v; };\
        [at('visible', 'hidden', 90), at('visible', 'hidden', 100), at('hidden', 'visible', 10), at('hidden', 'hidden', 50), at('auto', 'visible', 30), at('auto', 'hidden', 90)].join()";
    assert_eq!(eval(&e, &mut page, js), "visible,hidden,visible,hidden,auto,auto");
}

#[test]
fn content_visibility_auto_skips_only_what_is_far_from_the_viewport() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { content-visibility: auto; contain-intrinsic-size: 10px 20px; width: 10px } i { display: block; height: 10px } #gap { height: 5000px }</style>\
         <div class=t id=near><i></i></div><div id=gap></div><div class=t id=far><i tabindex=0>x</i></div>",
    );
    let js = "const h = () => [near, far].map(x => x.getBoundingClientRect().height).join();\
        const out = [h(), getComputedStyle(far).contentVisibility, getComputedStyle(far).contain, '[' + far.innerText + ']'];\
        getSelection().selectAllChildren(far); out.push(h()); getSelection().empty(); out.push(h());\
        far.firstElementChild.focus({preventScroll: true}); out.push(document.activeElement === far.firstElementChild, h()); out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "10,20 auto none [] 10,10 10,20 true 10,10");
}

#[test]
fn a_skipped_element_is_revealed_to_be_scrolled_to() {
    let (e, mut page) = load(
        "<!doctype html><style>.t { content-visibility: auto; contain-intrinsic-size: 10px 20px } #gap { height: 5000px } #end { height: 3000px }</style>\
         <div id=gap></div><div class=t><div style='height: 100px'></div><p id=p style='margin:0; height: 10px'></p></div><div id=end></div>",
    );
    let js = "document.getElementById('p').scrollIntoView(); String(document.scrollingElement.scrollTop)";
    assert_eq!(eval(&e, &mut page, js), "5108");
}

#[test]
fn style_containment_scopes_the_quote_depth() {
    let (e, mut page) = load(
        "<!doctype html><style>div { quotes: 'A' 'Z' '1' '999'; font: 20px/1 monospace; width: max-content } div::before, span::before { content: open-quote } div::after { content: close-quote } span { contain: style }</style>\
         <div id=a><span></span></div><div id=b>A1Z</div><style>#b::before, #b::after { content: none }</style>",
    );
    assert_eq!(eval(&e, &mut page, "a.offsetWidth === b.offsetWidth ? 'same' : a.offsetWidth + ' ' + b.offsetWidth"), "same");
}

#[test]
fn skipped_contents_have_geometry_when_asked_and_no_inner_text() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } .a { content-visibility: auto } .t { width: 12px; height: 34px }</style>\
         <div style='height: 3000px'></div><div class=a><div class=a><div class=t id=one></div></div></div><div id=h style='content-visibility: hidden'>no</div><span id=i style='content-visibility: hidden'>yes</span>",
    );
    let js = "const r = one.getBoundingClientRect(); [r.width, r.y, one.getBoundingClientRect().height, h.innerText + '.', i.innerText].join()";
    assert_eq!(eval(&e, &mut page, js), "12,3000,34,.,yes");
}

const AUTO: &str = "<!doctype html><style>.a { content-visibility: auto }</style><div id=c><p>top</p><div style='height: 5000px'></div><div class=a id=a><p>far needle</p></div></div>";

#[test]
fn text_skipped_far_from_view_is_found_selected_and_left_out_of_inner_text() {
    let (e, mut page) = load(AUTO);
    e.update_rendering(&mut page);
    // Chrome 159: innerText leaves skipped text out, a selection does not.
    assert_eq!(eval(&e, &mut page, "c.innerText.trim() + '|' + a.innerText"), "top|");
    let fonts = page.fonts.clone();
    page.select_all();
    e.flush_display_list(&mut page);
    assert!(page.selection_text(&fonts).contains("far needle"), "{}", page.selection_text(&fonts));
    eval(&e, &mut page, "getSelection().removeAllRanges(); ''");
    e.update_rendering(&mut page);
    let found = e.find_in_page(&mut page, "NEEDLE");
    assert_eq!(found.len(), 1);
    // Going to the match: it stays laid out where it was found.
    e.set_page_scroll(&mut page, 0.0, found[0].y - 100.0);
    e.update_rendering(&mut page);
    assert_eq!(e.find_in_page(&mut page, "needle"), found);
    assert_eq!(e.find_in_page(&mut page, "").len(), 0);
}

#[test]
fn the_embedder_scrolls_to_a_fragment_in_skipped_contents() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } .a { content-visibility: auto; contain-intrinsic-size: 100px }</style><div style='height: 5000px'></div><div class=a><div style='height: 30px'></div><div id=t>target</div></div><div style='height: 3000px'></div>");
    e.flush_display_list(&mut page);
    assert_eq!(e.fragment_scroll(&mut page, "#t"), Some(5030.0));
}

/// A heading under a fixed bar: the page says how much to keep free above it.
#[test]
fn the_embedder_scrolls_to_a_fragment_below_its_scroll_margin() {
    for (css, y) in [("", 2000.0), ("h2 { scroll-margin-top: 80px }", 1920.0), ("html { scroll-padding-top: 10% }", 1940.0),
        ("html { scroll-padding: 30px } h2 { scroll-margin: 80px 0 100px }", 1890.0), ("h2 { scroll-margin-top: 3000px }", 0.0)] {
        let (e, mut page) = load(&format!("<!doctype html><style>body, h2 {{ margin: 0 }} {css}</style><div style='height: 2000px'></div><h2 id=t>target</h2><div style='height: 3000px'></div>"));
        e.flush_display_list(&mut page);
        assert_eq!(e.fragment_scroll(&mut page, "#t"), Some(y), "{css}");
        assert_eq!(e.fragment_scroll(&mut page, "#top"), Some(0.0), "{css}");
    }
}

#[test]
fn an_embedder_reading_the_whole_page_skips_nothing() {
    let mut e = Engine::new_bundled_fonts_only();
    e.render_skipped_contents = true;
    let mut page = e.load_html(AUTO, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    e.flush_display_list(&mut page);
    assert_eq!(page.find_text(&page.fonts, "needle").len(), 1);
}

#[test]
fn skipped_contents_are_rendered_while_printing() {
    let (e, mut page) = load(AUTO);
    e.flush_display_list(&mut page);
    assert_eq!(page.find_text(&page.fonts, "needle").len(), 0);
    e.render_whole_page(&mut page, true);
    assert_eq!(page.find_text(&page.fonts, "needle").len(), 1);
    e.render_whole_page(&mut page, false);
    assert_eq!(page.find_text(&page.fonts, "needle").len(), 0);
}

fn sections() -> String {
    let mut html = String::from("<!doctype html><style>body { margin: 0 } .a { content-visibility: auto; contain-intrinsic-size: auto 100px }</style>");
    for i in 0..200 {
        html += &format!("<div class=a><div style='height: {}px'>section {i}</div></div>", 80 + i * 37 % 240);
    }
    html
}

/// The text at the top of the viewport and its offset from it.
fn top_of_view(page: &Page) -> (String, f32) {
    let run = page.text_runs().into_iter().filter(|r| r.rect.y >= page.page_scroll.1).min_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
    run.map(|r| (r.text.to_string(), r.rect.y - page.page_scroll.1)).unwrap_or_default()
}

#[test]
fn scrolling_through_many_skipped_sections_neither_jumps_nor_oscillates() {
    // (Without scripts nothing else records the remembered sizes.)
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = e.load_html(&sections(), Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    e.flush_display_list(&mut page);
    for down in [true, false] {
        for _ in 0..80 {
            // One step: what was 300px further is now where it was.
            let step = if down { 300.0 } else { -300.0 };
            let target = (page.page_scroll.1 + step).clamp(0.0, (page.content_height() - 600.0).max(0.0));
            let moved = target - page.page_scroll.1;
            let before = page.text_runs().into_iter().find(|r| r.rect.y - page.page_scroll.1 - moved >= 0.0).map(|r| (r.text.to_string(), r.rect.y - target));
            e.set_page_scroll(&mut page, 0.0, target);
            e.flush_display_list(&mut page);
            if let Some((text, offset)) = before {
                let now = page.text_runs().into_iter().find(|r| *r.text == *text).map(|r| r.rect.y - page.page_scroll.1);
                assert!(now.is_some_and(|y| (y - offset).abs() < 1.0), "{text} at {offset} moved to {now:?} ({down}, {})", top_of_view(&page).0);
            }
            // Settled: another frame changes nothing.
            let (scroll, height) = (page.page_scroll, page.content_height());
            e.update_rendering(&mut page);
            e.flush_display_list(&mut page);
            assert_eq!((page.page_scroll, page.content_height()), (scroll, height));
        }
    }
}

#[test]
fn skipping_starts_beyond_what_the_compositor_rasterizes_ahead() {
    // Two viewports below a 600px one, where tiles are already painted.
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 }</style><div style='height: 1750px'></div><div style='content-visibility: auto'>tile</div>");
    e.flush_display_list(&mut page);
    assert_eq!(page.find_text(&page.fonts, "tile").len(), 1);
}

#[test]
fn inner_text_of_visible_auto_contents_is_there_before_the_first_frame() {
    let (e, mut page) = load("<!doctype html><div id=a style='content-visibility: auto'>near</div><script>window.read = a.innerText</script>");
    assert_eq!(eval(&e, &mut page, "read"), "near");
}

#[test]
fn a_shown_element_keeps_its_size_when_it_is_skipped_again_without_scripts() {
    let mut e = Engine::new_bundled_fonts_only();
    let mut page = e.load_html("<!doctype html><style>body { margin: 0 }</style><div style='content-visibility: auto; contain-intrinsic-size: auto 100px'><div style='height: 300px'></div></div><p style='margin: 0'>after</p><div style='height: 9000px'></div>", Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    e.flush_display_list(&mut page);
    let shown = page.find_text(&page.fonts, "after")[0].y;
    e.set_page_scroll(&mut page, 0.0, 6000.0);
    e.flush_display_list(&mut page);
    assert_eq!(page.find_text(&page.fonts, "after")[0].y, shown);
}

#[test]
fn inner_text_of_an_auto_element_just_inserted_in_view_is_there() {
    let (e, mut page) = load("<!doctype html><body><div style='content-visibility: auto'>first</div></body>");
    e.flush_display_list(&mut page);
    let js = "var d = document.createElement('div'); d.style.contentVisibility = 'auto'; d.textContent = 'new'; document.body.prepend(d); d.innerText";
    assert_eq!(eval(&e, &mut page, js), "new");
}

#[test]
fn find_reveals_skipped_text_as_it_reads_when_laid_out() {
    let (e, mut page) = load(
        "<!doctype html><style>.a { content-visibility: auto; contain-intrinsic-size: 100px } .g::before { content: 'generated words ' }</style><div style='height: 5000px'></div>\
         <div class=a><p>far\n      needle here</p></div><div class=a><p class=g>end</p></div><div class=a><div class=a><p style='text-transform: uppercase'>stra\u{df}e</p></div></div><div class=a id=other><p>nothing</p></div>",
    );
    for query in ["far needle", "generated words", "STRASSE"] {
        assert_eq!(e.find_in_page(&mut page, query).len(), 1, "{query}");
    }
    // Only the elements with a match are laid out.
    assert_eq!(page.find_text(&page.fonts, "nothing").len(), 0);
    // A mutation is searched again.
    eval(&e, &mut page, "other.firstChild.textContent = 'now a strasse'; ''");
    assert_eq!(e.find_in_page(&mut page, "strasse").len(), 2);
}

#[test]
fn a_search_reads_again_only_the_elements_that_changed() {
    let mut html = String::from("<!doctype html><style>.a { content-visibility: auto; contain-intrinsic-size: 100px }</style><div id=clock>0</div><div style='height: 5000px'></div>");
    for i in 0..200 {
        html += &format!("<div class=a id=s{i}><p>section {i}</p></div>");
    }
    let (e, mut page) = load(&html);
    assert_eq!(e.find_in_page(&mut page, "needle").len(), 0);
    let read = page.find_scans();
    assert_eq!(read, 200);
    eval(&e, &mut page, "clock.textContent = '1'; ''");
    assert_eq!(e.find_in_page(&mut page, "needle").len(), 0);
    assert_eq!((page.find_scans(), page.find_retry_in()), (read, None));
    eval(&e, &mut page, "s150.firstChild.textContent = 'a needle'; ''");
    assert_eq!(e.find_in_page(&mut page, "needle").len(), 1);
    assert_eq!(page.find_scans(), read + 1);
    // Another query is matched against the text already read.
    assert_eq!(e.find_in_page(&mut page, "section 7").len(), 11);
    assert_eq!(page.find_scans(), read + 1);
}

#[test]
fn a_search_picks_up_changes_it_cannot_pin_on_elements() {
    let (e, mut page) = load("<!doctype html><style>.a { content-visibility: auto; contain-intrinsic-size: 100px }</style><style id=sheet></style><div style='height: 5000px'></div><div class=a><p>word</p></div>");
    assert_eq!(e.find_in_page(&mut page, "needle").len(), 0);
    eval(&e, &mut page, "sheet.textContent = 'p:has(+ i), p::after { content: \" needle\" }'; ''");
    let found = e.find_in_page(&mut page, "needle").len();
    // Now, or after the delay it asks for.
    if let Some(wait) = page.find_retry_in() {
        std::thread::sleep(wait);
        assert_eq!(e.find_in_page(&mut page, "needle").len(), 1);
    } else {
        assert_eq!(found, 1);
    }
}

#[test]
fn hidden_contents_have_geometry_when_asked_and_are_not_painted() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 } #o { content-visibility: hidden; width: 100px; height: 100px } .c { height: 20px; margin-left: 5px; width: 30px }</style>\
         <div id=o><div class=c id=a>one</div><div style='content-visibility: hidden'><div class=c id=b>two</div></div></div><div id=after>after</div>",
    );
    let js = "[a.offsetLeft, a.offsetWidth, a.getClientRects().length, b.getBoundingClientRect().height, o.offsetHeight, after.offsetTop].join()";
    assert_eq!(eval(&e, &mut page, js), "5,30,1,20,100,100");
    // A change is seen at once.
    assert_eq!(eval(&e, &mut page, "a.style.width = '40px'; String(a.offsetWidth)"), "40");
    e.flush_display_list(&mut page);
    assert_eq!(page.find_text(&page.fonts, "one").len(), 0);
    assert_eq!(page.find_text(&page.fonts, "after").len(), 1);
}

#[test]
fn resize_observers_wait_for_skipped_contents_to_be_rendered() {
    let (e, mut page) = load(
        "<!doctype html><div id=c><div id=r style='width: 50px; height: 50px'></div></div><script>window.seen = []; new ResizeObserver(es => seen.push(es[0].contentRect.width)).observe(r)</script>",
    );
    e.update_rendering(&mut page);
    assert_eq!(eval(&e, &mut page, "seen.join()"), "50");
    eval(&e, &mut page, "c.style.contentVisibility = 'hidden'; r.style.width = '100px'; ''");
    e.update_rendering(&mut page);
    assert_eq!(eval(&e, &mut page, "seen.join()"), "50");
    eval(&e, &mut page, "c.style.contentVisibility = ''; ''");
    e.update_rendering(&mut page);
    assert_eq!(eval(&e, &mut page, "seen.join()"), "50,100");
}

#[test]
fn forced_hidden_contents_are_not_hit_and_boxless_elements_force_nothing() {
    let (e, mut page) = load(
        "<!doctype html><body style='margin:0; font: 20px monospace'><div id=h style='content-visibility: hidden; height: 100px'><div id=n style='display: none'></div><div style='display: none'><span id=m>x</span></div><div id=k style='display: contents'></div><p id=p style='margin: 0'>word word</p></div>",
    );
    e.update_rendering(&mut page);
    let layouts = |page: &rabbithole_engine::Page| page.incr.stats.layout_full + page.incr.stats.layout_incremental;
    let before = layouts(&page);
    assert_eq!(eval(&e, &mut page, "[n.getBoundingClientRect().width, m.offsetWidth, k.getClientRects().length].join()"), "0,0,0");
    assert_eq!(layouts(&page), before);
    let hit = "(() => { const r = p.getBoundingClientRect(), x = r.left + 25, y = r.top + 10; const c = document.caretPositionFromPoint(x, y); return [r.height > 0, c !== null && c.offsetNode === p.firstChild]; })().join()";
    assert_eq!(eval(&e, &mut page, hit), "true,false");
    assert_eq!(eval(&e, &mut page, "(() => { const r = p.getBoundingClientRect(), x = r.left + 25, y = r.top + 10; return [document.elementFromPoint(x, y).id, document.elementsFromPoint(x, y).includes(p)]; })().join()"), "h,false");
}

/// A few animation frames, as an embedder runs them.
fn frames(e: &Engine, page: &mut Page) {
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        e.tick(page);
        e.update_rendering(page);
        e.flush_display_list(page);
    }
}

const ANIMATED: &str = "<!doctype html><style>@keyframes a { from { opacity: 0 } to { opacity: 1 } } #t { height: 100px; animation: a 10s linear 2 } .auto { content-visibility: auto }</style><div id=s></div><div id=c><div id=t></div></div><script>window.log = []; for (const n of ['iteration', 'end']) t.addEventListener('animation' + n, () => log.push(n));</script>";

/// Run frames until the page asks for no more; false when it keeps asking.
fn goes_idle(e: &Engine, page: &mut Page) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        if page.next_script_due().is_none() {
            return true;
        }
        frames(e, page);
    }
    eprintln!("still due at {:?}", page.next_script_due());
    false
}

/// `hide` puts the animation in skipped contents and `show` brings it back.
fn held_while_skipped(setup: &str, hide: &str, show: impl FnOnce(&Engine, &mut Page)) {
    let (e, mut page) = load(ANIMATED);
    eval(&e, &mut page, setup);
    frames(&e, &mut page);
    eval(&e, &mut page, "window.an = t.getAnimations()[0]; an.finished.then(() => log.push('finished')); ''");
    eval(&e, &mut page, hide);
    frames(&e, &mut page);
    eval(&e, &mut page, "an.currentTime = 15000; ''");
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "[log.join(), getComputedStyle(t).opacity.slice(0, 3)].join('|')"), "|0.5");
    eval(&e, &mut page, "an.currentTime = 19999; ''");
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "");
    // Past its end and held: nothing left to wake up for.
    assert!(goes_idle(&e, &mut page));
    show(&e, &mut page);
    frames(&e, &mut page);
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.slice().sort().join()"), "end,finished");
}

#[test]
fn animations_in_hidden_contents_report_nothing_until_shown() {
    held_while_skipped("''", "c.style.contentVisibility = 'hidden'; ''", |e, page| {
        eval(e, page, "c.style.contentVisibility = ''; ''");
    });
}

#[test]
fn animations_in_offscreen_auto_contents_report_nothing_until_shown() {
    held_while_skipped("c.className = 'auto'; ''", "s.style.height = '5000px'; ''", |e, page| {
        eval(e, page, "s.style.height = '0'; ''");
    });
}

#[test]
fn scrolling_offscreen_auto_contents_into_view_delivers_held_events() {
    // No style changes after the animation is held: scrolling alone shows it.
    held_while_skipped("c.className = 'auto'; ''", "s.style.height = '5000px'; ''", |e, page| {
        e.set_page_scroll(page, 0.0, 4500.0);
    });
}

#[test]
fn a_held_animation_that_a_script_changes_runs_and_is_held_again() {
    let (e, mut page) = load(ANIMATED);
    frames(&e, &mut page);
    eval(&e, &mut page, "window.an = t.getAnimations()[0]; c.style.contentVisibility = 'hidden'; an.currentTime = 19999; ''");
    assert!(goes_idle(&e, &mut page));
    eval(&e, &mut page, "an.finished.then(() => log.push('finished')); ''");
    for change in ["an.currentTime = 5000", "an.currentTime = 19999; an.reverse()", "an.currentTime = 1; an.playbackRate = 1", "an.effect.updateTiming({ iterations: 3 })"] {
        eval(&e, &mut page, &format!("{change}; ''"));
        assert!(page.next_script_due().is_some(), "{change}: running again");
        // (`reverse()` is pending until a frame.)
        frames(&e, &mut page);
        eval(&e, &mut page, "an.currentTime = an.playbackRate < 0 ? 1 : an.effect.getComputedTiming().endTime - 1; ''");
        frames(&e, &mut page);
        assert!(goes_idle(&e, &mut page), "{change}: held again");
        assert_eq!(eval(&e, &mut page, "log.join()"), "", "{change}");
    }
    eval(&e, &mut page, "c.style.contentVisibility = ''; ''");
    frames(&e, &mut page);
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.slice().sort().join()"), "end,finished");
}

#[test]
fn a_held_animation_that_is_seeked_back_keeps_being_sampled() {
    let (e, mut page) = load(ANIMATED);
    frames(&e, &mut page);
    eval(&e, &mut page, "window.an = t.getAnimations()[0]; c.style.contentVisibility = 'hidden'; an.currentTime = 19999; ''");
    frames(&e, &mut page);
    assert!(goes_idle(&e, &mut page));
    eval(&e, &mut page, "an.currentTime = 1000; ''");
    let opacity = "getComputedStyle(t).opacity";
    let before: f32 = eval(&e, &mut page, opacity).parse().unwrap();
    for _ in 0..5 {
        frames(&e, &mut page);
    }
    let after: f32 = eval(&e, &mut page, opacity).parse().unwrap();
    assert!(after > before, "{before} then {after}");
}

#[test]
fn hidden_contents_do_not_intersect_for_an_observer() {
    let (e, mut page) = load("<!doctype html><style>div { width: 100px; height: 100px }</style><div id=c><div id=t></div></div><script>window.log = []; new IntersectionObserver(es => es.forEach(x => log.push(x.isIntersecting))).observe(document.getElementById('t'));</script>");
    frames(&e, &mut page);
    eval(&e, &mut page, "document.getElementById('c').style.contentVisibility = 'hidden'; ''");
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "true,false");
    eval(&e, &mut page, "document.getElementById('c').style.contentVisibility = ''; ''");
    frames(&e, &mut page);
    assert_eq!(eval(&e, &mut page, "log.join()"), "true,false,true");
}

#[test]
fn hidden_contents_cannot_be_scrolled_to() {
    let (e, mut page) = load("<!doctype html><style>#s { height: 3000px } #c { height: 150px; content-visibility: hidden } #t { height: 100px }</style><div id=s></div><div id=c><div id=t></div></div><div id=v style='height: 900px'></div>");
    let js = "const y = () => document.scrollingElement.scrollTop, out = []; document.getElementById('t').getBoundingClientRect(); document.getElementById('t').scrollIntoView(); out.push(y()); location.hash = 't'; out.push(y()); \
        document.getElementById('v').scrollIntoView(); out.push(y() > 0); out.join()";
    assert_eq!(eval(&e, &mut page, js), "0,0,true");
}
