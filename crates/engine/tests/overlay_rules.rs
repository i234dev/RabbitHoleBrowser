//! What goes on after the user took an overlay away: it does not come back;
//! and on a site the user chose, it is not seen at all. And what is not to
//! be touched there (`tests/pages/overlays`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use rabbithole_engine::net::Url;
use rabbithole_engine::overlays::{valid_rule, Removed, Sites};
use rabbithole_engine::{Engine, Modifiers, Page, Viewport};

macro_rules! page {
    ($name:literal) => { include_str!(concat!("../../../tests/pages/overlays/", $name, ".html")) };
}

const M: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, meta: false };

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e
}

/// The site of the pages here, with these rules.
fn sites<S: AsRef<str>>(rules: &[S]) -> Arc<Sites> {
    let text: String = rules.iter().map(|r| format!("example.test##{}\n", r.as_ref())).collect();
    Arc::new(Sites::new([(&"example.test".to_string(), &text)]))
}

fn on(rules: &[&str]) -> Engine {
    let mut e = engine();
    e.loader.overlay_sites = sites(rules);
    e
}

fn load(e: &mut Engine, html: &str) -> Page {
    let mut page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 400.0, height: 700.0 });
    e.tick(&mut page);
    page
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    let out = e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string();
    e.restyle(page);
    out
}

/// The looks that are due from now on for a minute, as if time went by.
fn wait(e: &Engine, page: &mut Page) -> Vec<Removed> {
    e.restyle(page);
    let end = Instant::now() + Duration::from_secs(60);
    let mut out = Vec::new();
    while let Some(at) = page.overlay_look_due().filter(|&at| at < end) {
        out.extend(e.look_for_overlays(page, at));
    }
    out
}

fn locked(e: &Engine, page: &Page) -> bool {
    e.viewport_scroll_lock(page).1
}

fn reachable(page: &Page) -> bool {
    let main = page.doc.find_element("main").unwrap();
    page.node_at_viewport(200.0, 350.0).is_some_and(|n| n == main || page.doc.is_ancestor(main, n))
}

fn seen(page: &Page, id: &str) -> bool {
    page.doc.element_by_id(id).is_some_and(|n| page.layout_rect_of(n).is_some_and(|r| r.w * r.h > 0.0))
}

/// The page of `dialog-press`, which has nothing over it, with `extra`.
fn plain(extra: &str) -> String {
    format!("{}{extra}", page!("dialog-press"))
}

const WALL: &str = "<div id=wall class='app-wall' style='position:fixed;inset:0;background:#fff;z-index:9'><p>Get the app to go on</p><button>Open the app</button></div><script>document.body.classList.add('stop-scroll')</script>";

// ------------------------------------------------------ what comes back

#[test]
fn a_page_nobody_asked_about_is_not_watched() {
    let mut e = engine();
    let mut page = load(&mut e, &plain(WALL));
    assert!(page.overlay_look_due().is_none());
    // Nor is one where nothing was found.
    let mut page = load(&mut e, page!("app"));
    e.remove_overlays(&mut page, false);
    eval(&e, &mut page, "document.body.append(document.createElement('dialog')); document.querySelector('dialog').showModal()");
    assert!(page.overlay_look_due().is_none());
}

#[test]
fn a_wall_that_is_put_back_goes_again() {
    for renamed in [false, true] {
        let mut e = engine();
        let mut page = load(&mut e, &plain(WALL));
        assert_eq!(e.remove_overlays(&mut page, false), Removed { hidden: 1, freed: true, ..Default::default() });
        assert!(wait(&e, &mut page).is_empty(), "at rest");
        for i in 0..5 {
            let name = if renamed { format!("x{i}q7z") } else { "app-wall".into() };
            let id = if renamed { format!("k{i}") } else { "wall".into() };
            eval(&e, &mut page, &format!("(() => {{ const w = document.querySelector('[data-last]') || wall, n = w.cloneNode(true); n.dataset.last = 1; n.className = '{name}'; n.id = '{id}'; w.remove(); document.body.append(n); }})()"));
            let first = page.overlay_look_due().is_some();
            let found = wait(&e, &mut page);
            assert!(reachable(&page) && !locked(&e, &page), "{name}");
            // (The second time a rule has it, and nobody sees it.)
            assert!(first && (found.len() == 1) == (renamed || i == 0), "{name}: {found:?}");
        }
        e.show_overlays(&mut page);
        assert!(!reachable(&page) && locked(&e, &page));
        eval(&e, &mut page, "document.body.append(document.body.lastElementChild.cloneNode(true))");
        assert!(page.overlay_look_due().is_none() && !reachable(&page), "the user wants to see it");
    }
}

#[test]
fn something_else_that_opens_later_stays() {
    let mut e = engine();
    let mut page = load(&mut e, &plain(WALL));
    e.remove_overlays(&mut page, false);
    let other = WALL.replace("Get the app to go on", "Order the posts by date?").replace("app-wall", "order-box").replace("id=wall", "id=order").split("<script>").next().unwrap().to_string();
    eval(&e, &mut page, &format!("document.body.insertAdjacentHTML('beforeend', `{other}`)"));
    assert!(wait(&e, &mut page).is_empty() && seen(&page, "order"));
    // With the same names, and a password in it.
    let sign_in = WALL.replace("<p>Get the app to go on</p>", "<p>Get the app to go on</p><input type=password>").replace("id=wall", "id=enter").split("<script>").next().unwrap().to_string();
    eval(&e, &mut page, &format!("order.remove(); document.body.insertAdjacentHTML('beforeend', `{sign_in}`)"));
    assert!(wait(&e, &mut page).is_empty() && seen(&page, "enter"));
}

/// A framework can show every dialog in the same element.
#[test]
fn an_element_that_was_taken_away_can_be_used_for_something_else() {
    let mut e = engine();
    let mut page = load(&mut e, &plain(&format!("{WALL}<button id=enter style='position:absolute;left:200px;top:0;width:120px;height:40px' onclick=\"wall.innerHTML = '<nav><a href=#x>News</a> <a href=#y>Popular posts</a></nav>'\">Menu</button>")));
    e.remove_overlays(&mut page, false);
    // The page changes something in it: still the wall.
    eval(&e, &mut page, "wall.lastElementChild.append('!')");
    wait(&e, &mut page);
    assert!(!seen(&page, "wall"));
    eval(&e, &mut page, "wall.innerHTML = '<p>Sign in</p><input type=password>'");
    assert!(seen(&page, "wall") && wait(&e, &mut page).is_empty() && seen(&page, "wall"));
    let mut page = load(&mut e, &plain(&format!("{WALL}<button id=enter style='position:absolute;left:200px;top:0;width:120px;height:40px' onclick=\"wall.innerHTML = '<nav><a href=#x>News</a> <a href=#y>Popular posts</a></nav>'\">Menu</button>")));
    e.remove_overlays(&mut page, false);
    e.click_at(&mut page, 260.0, 20.0, M);
    e.restyle(&mut page);
    assert!(seen(&page, "wall") && wait(&e, &mut page).is_empty() && seen(&page, "wall"));
}

#[test]
fn listeners_that_come_later_do_not_stop_the_page_for_long() {
    let mut e = engine();
    let mut page = load(&mut e, page!("touchmove-document"));
    e.remove_overlays(&mut page, false);
    page.note_overlay_listeners();
    wait(&e, &mut page);
    eval(&e, &mut page, "document.addEventListener('touchmove', e => { e.preventDefault(); }, { passive: false })");
    assert!(e.touch_listeners(&page).0);
    page.note_overlay_listeners();
    wait(&e, &mut page);
    assert!(!e.touch_listeners(&page).0);
    page.note_overlay_listeners();
    assert!(wait(&e, &mut page).is_empty() && page.overlay_look_due().is_none());
}

#[test]
fn a_page_that_is_fixed_in_place_again_is_let_go_again() {
    let mut e = engine();
    let mut page = load(&mut e, page!("body-fixed"));
    e.remove_overlays(&mut page, false);
    eval(&e, &mut page, "document.body.style.position = 'static'");
    wait(&e, &mut page);
    eval(&e, &mut page, "document.body.style.position = 'fixed'");
    wait(&e, &mut page);
    assert!(page.viewport_scroll_end().1 > 300.0 && reachable(&page));
}

#[test]
fn a_page_that_adds_things_without_end_is_not_searched_all_the_time() {
    let mut e = on(&[]);
    let mut page = load(&mut e, &plain("<div id=wrap></div>"));
    let (start, mut now, mut looks) = (Instant::now(), Instant::now(), 0);
    for i in 0..1000 {
        eval(&e, &mut page, &format!("wrap.insertAdjacentHTML('beforeend', '<i style=\"position:fixed;right:{i}px;bottom:0;width:9px;height:9px\"></i>')"));
        now = now.max(Instant::now()) + Duration::from_millis(120);
        if page.overlay_look_due().is_some_and(|d| d <= now) {
            e.look_for_overlays(&mut page, now);
            looks += 1;
        }
    }
    let minutes = now.duration_since(start).as_secs() as usize / 60 + 1;
    assert!(looks > 0 && looks <= 21 * minutes, "{looks} in {minutes} min");
}

// ------------------------------------------------------------- the rules

#[test]
fn a_rule_wins_over_anything_the_page_says() {
    let mut e = on(&[".app-wall"]);
    for (what, extra) in [
        ("inline", "<div id=wall class=app-wall style='display:flex!important;position:fixed;inset:0;background:#fff'>x</div>"),
        ("layer", "<style>@layer a { .app-wall { display: block !important } } #wall { display: revert !important; position: fixed; inset: 0; background: #fff }</style><div id=wall class=app-wall>x</div>"),
        ("animation", "<style>@keyframes a { from, to { display: block; opacity: .9 } } .app-wall { animation: a 9s infinite; position: fixed; inset: 0; background: #fff }</style><div id=wall class=app-wall>x</div>"),
        ("transition", "<style>.app-wall { transition: all 9s allow-discrete; position: fixed; inset: 0; background: #fff }</style><div id=wall class=app-wall>x</div>"),
        ("pseudo", "<style>.app-wall { position: fixed; inset: 0; background: #fff } .app-wall::before { content: 'x'; position: fixed; inset: 0 }</style><div id=wall class=app-wall></div>"),
    ] {
        let mut page = load(&mut e, &plain(extra));
        assert!(reachable(&page) && !seen(&page, "wall"), "{what}");
        // The page can say it again.
        eval(&e, &mut page, "wall.style.setProperty('display', 'grid', 'important')");
        e.tick(&mut page);
        assert!(reachable(&page), "{what} again");
        assert_eq!(eval(&e, &mut page, "getComputedStyle(wall).display"), "none", "{what}");
    }
}

#[test]
fn a_rule_reaches_into_shadow_trees_new_ones_too() {
    let mut e = on(&[".sheet", ".dim"]);
    for html in [page!("sheet-open"), page!("sheet-closed")] {
        let mut page = load(&mut e, html);
        assert!(reachable(&page) && e.overlays_removed(&page));
        eval(&e, &mut page, "{ const h = document.createElement('div'); document.body.append(h); h.attachShadow({ mode: 'closed' }).innerHTML = '<p class=sheet style=\"position:fixed;inset:0;background:red\">late</p>'; }");
        assert!(reachable(&page), "attached later");
        assert!(wait(&e, &mut page).iter().any(|r| r.freed) && !locked(&e, &page));
    }
}

#[test]
fn a_rule_is_no_part_of_the_page() {
    let say = "document.documentElement.outerHTML + document.styleSheets.length + document.adoptedStyleSheets.length + document.getAnimations().length";
    let html = plain("<div class=app-wall>x</div><div class=other>y</div>");
    let (mut e, mut with) = (engine(), on(&[".app-wall"]));
    let (mut a, mut b) = (load(&mut e, &html), load(&mut with, &html));
    assert_eq!(eval(&e, &mut a, say), eval(&with, &mut b, say));
}

#[test]
fn a_rule_takes_only_what_it_names_and_comes_and_goes_with_it() {
    let mut e = on(&[".list > .app-wall"]);
    let mut page = load(&mut e, &plain("<div class=list><p id=a class=app-wall>a</p><p id=b>b</p></div><div id=box><p id=c class=app-wall>c</p></div>"));
    assert_eq!(["a", "b", "c"].map(|id| seen(&page, id)), [false, true, true]);
    eval(&e, &mut page, "a.className = ''; b.className = 'app-wall'; box.className = 'list'");
    assert_eq!(["a", "b", "c"].map(|id| seen(&page, id)), [true, false, false]);
}

#[test]
fn the_page_itself_and_a_rule_that_says_nothing_are_left_alone() {
    let mut e = on(&["*", "div", ".x, html", ".locked"]);
    let mut page = load(&mut e, &plain("<script>document.documentElement.className = document.body.className = 'locked'</script>"));
    assert!(reachable(&page));
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.body).display"), "block");
}

#[test]
fn what_the_user_needs_is_shown_though_a_rule_names_it() {
    let mut e = on(&[".dim"]);
    for (what, html) in [("sign in", page!("sign-in")), ("payment", page!("payment"))] {
        let mut page = load(&mut e, html);
        assert!(!reachable(&page), "{what}");
        assert!(wait(&e, &mut page).is_empty() && !reachable(&page) && locked(&e, &page), "{what}");
    }
    // A password that comes when it is hidden already.
    let mut page = load(&mut e, &plain("<div id=late class=dim style='display:block'><p>Wait</p><span id=slot></span></div>"));
    assert!(!seen(&page, "late"));
    eval(&e, &mut page, "slot.innerHTML = '<b><input type=password></b>'");
    assert!(seen(&page, "late"));
    // Among more changes than are written down.
    let mut page = load(&mut e, &plain("<div id=late class=dim style='display:block'><p>Wait</p><span id=slot></span></div>"));
    eval(&e, &mut page, "slot.innerHTML = '<b><input type=password></b>'; for (let i = 0; i < 60000; i++) document.body.dataset.a = i");
    assert!(seen(&page, "late"));
    // What the user opened.
    let mut page = load(&mut e, page!("dialog-press"));
    e.click_at(&mut page, 20.0, 20.0, M);
    e.restyle(&mut page);
    assert!(!reachable(&page) && seen(&page, "dim"));
    assert!(wait(&e, &mut page).is_empty() && seen(&page, "dim"));
    // The same, opened by the page.
    let mut page = load(&mut e, page!("dialog-press"));
    eval(&e, &mut page, "document.getElementById('open').click()");
    assert!(reachable(&page) && !seen(&page, "dim"));
}

#[test]
fn a_modal_a_rule_hides_holds_nothing() {
    let mut e = on(&["#ask"]);
    let mut page = load(&mut e, page!("modal"));
    assert!(reachable(&page) && e.cancel_modal(&mut page).is_none());
    e.show_overlays(&mut page);
    assert!(!reachable(&page) && e.cancel_modal(&mut page).is_some());
}

#[test]
fn a_page_is_let_go_by_a_rule_alone() {
    let html = plain("<script>document.body.classList.add('stop-scroll')</script>");
    for (rules, free) in [(&[][..], false), (&["+js(rh-unlock-scroll)"][..], true)] {
        let mut e = on(rules);
        let mut page = load(&mut e, &html);
        wait(&e, &mut page);
        assert_eq!(!locked(&e, &page), free);
    }
    let html = plain("<script>document.addEventListener('touchmove', e => e.preventDefault(), { passive: false })</script>");
    for ignore_touch in [false, true] {
        let mut e = on(if ignore_touch { &["+js(rh-ignore-touch)"] } else { &[] });
        let mut page = load(&mut e, &html);
        eval(&e, &mut page, "document.body.insertAdjacentHTML('beforeend', '<i style=\"position:fixed;top:0;width:9px;height:9px\"></i>')");
        wait(&e, &mut page);
        assert_eq!(e.touch_listeners(&page).0, !ignore_touch);
    }
}

// ------------------------------------------- a site the user chose

#[test]
fn a_plain_wall_goes_by_itself_on_a_site_the_user_chose() {
    for (what, html) in [("open", page!("sheet-open").to_string()), ("closed", page!("sheet-closed").to_string()), ("modal", page!("modal").to_string()), ("wall", plain(WALL)), ("fixed", page!("body-fixed").to_string()), ("touch", page!("touchmove-document").to_string())] {
        let mut e = on(&[]);
        let mut page = load(&mut e, &html);
        assert!(!reachable(&page), "{what}");
        assert_eq!(wait(&e, &mut page).len(), 1, "{what}");
        assert!(reachable(&page) && !locked(&e, &page) && page.viewport_scroll_end().1 > 300.0 && !e.touch_listeners(&page).0, "{what}");
        // Until the user wants to see it.
        e.show_overlays(&mut page);
        assert!(!reachable(&page) && wait(&e, &mut page).is_empty() && !reachable(&page), "{what}");
        // And the other way round.
        assert!(e.remove_overlays(&mut page, false).hidden > 0 && reachable(&page), "{what}");
    }
}

#[test]
fn nothing_else_goes_by_itself() {
    let cookies = "<div id=cookies style='position:fixed;inset:0;background:#fff;z-index:9'><p>We use cookies. Do you consent?</p><button>Accept all</button><button>Reject all</button></div><script>document.body.classList.add('stop-scroll')</script>";
    let ask = |inside: &str| plain(&WALL.replace("<button>", &format!("{inside}<button>")));
    let pages = [
        ("sign in", page!("sign-in").to_string()),
        ("payment", page!("payment").to_string()),
        ("e-mail", page!("typed").to_string()),
        ("menu", page!("menu").to_string()),
        ("application", page!("app").to_string()),
        ("cookies", plain(cookies)),
        ("choice", ask("<select><option>Spain</option></select>")),
        ("code", ask("<input inputmode=numeric>")),
        ("options", ask("<div role=radio>Yes</div>")),
        ("frame", ask("<iframe srcdoc='<p>x</p>' width=300 height=200></iframe>")),
        ("editor", ask("<div contenteditable>x</div>")),
        ("player", plain("<div style='position:fixed;inset:0;z-index:9;background:#000'><video style='width:100%;height:100%'></video></div>")),
        ("header and chat", plain("<div style='position:fixed;top:0;left:0;right:0;height:50px;z-index:9'>Forum</div><div style='position:fixed;right:9px;bottom:9px;width:50px;height:50px;z-index:9'>?</div>")),
        ("bar", plain("<div style='position:fixed;bottom:0;left:0;right:0;height:90px;z-index:9;background:#fff'><button>Add to cart</button></div><script>document.body.classList.add('stop-scroll')</script>")),
        ("the page", "<body style='margin:0;overflow:hidden'><div style='position:fixed;inset:0;overflow:auto'><main>All of it is here</main></div>".to_string()),
    ];
    for (what, html) in pages {
        let mut e = on(&[]);
        let mut page = load(&mut e, &html);
        let look = |page: &Page| ((0..70).map(|i| page.node_at_viewport(20.0 + (i % 7) as f32 * 60.0, 30.0 + (i / 7) as f32 * 65.0)).collect::<Vec<_>>(), e.viewport_scroll_lock(page), page.viewport_scroll_end());
        let before = look(&page);
        assert!(wait(&e, &mut page).is_empty(), "{what}");
        assert!(look(&page) == before && !e.overlays_removed(&page), "{what}");
    }
}

#[test]
fn what_the_user_opens_stays_on_a_site_the_user_chose() {
    let mut e = on(&[]);
    let mut page = load(&mut e, page!("dialog-press"));
    wait(&e, &mut page);
    e.click_at(&mut page, 20.0, 20.0, M);
    assert!(wait(&e, &mut page).is_empty() && !reachable(&page) && locked(&e, &page));
}

#[test]
fn a_site_is_chosen_and_left_while_its_page_is_open() {
    let mut e = engine();
    let mut page = load(&mut e, &plain(WALL));
    let site = sites(&[".app-wall", "+js(rh-unlock-scroll)"]);
    e.loader.overlay_sites = site.clone();
    e.overlay_sites_changed(&mut page);
    wait(&e, &mut page);
    assert!(reachable(&page) && !locked(&e, &page));
    e.loader.overlay_sites = Default::default();
    e.overlay_sites_changed(&mut page);
    e.show_overlays(&mut page);
    assert!(!reachable(&page) && locked(&e, &page));
    // Not in a frame of it, nor in one of another site in it.
    let mut e = engine();
    e.loader.overlay_sites = site;
    let page = load(&mut e, &plain("<iframe id=f srcdoc='<p class=app-wall>in a frame</p>'></iframe>"));
    let frame = page.frames.children[0].page.as_deref().unwrap();
    let p = frame.doc.find_element("p").unwrap();
    assert!(frame.layout_rect_of(p).is_some_and(|r| r.h > 0.0));
}

// ------------------------------------------------- the rules offered

fn offered(html: &str) -> Vec<String> {
    let mut e = engine();
    let mut page = load(&mut e, html);
    e.remove_overlays(&mut page, false);
    let rules = e.overlay_rules(&page);
    assert!(rules.iter().filter(|r| !r.starts_with("+js(")).all(|r| valid_rule(r)), "{rules:?}");
    rules
}

#[test]
fn a_rule_is_offered_by_the_name_of_what_was_hidden() {
    assert_eq!(offered(page!("sheet-closed")), ["app-sheet", "+js(rh-unlock-scroll)"]);
    let named = |attrs: &str| offered(&plain(&WALL.replace("id=wall class='app-wall'", attrs))).remove(0);
    assert_eq!(named("id=app-wall class=x"), "#app-wall");
    assert_eq!(named("id=b7d21 class='css-9d8f7 app-wall open'"), ".app-wall");
    assert_eq!(named("class='modal promo-app'"), ".promo-app");
    assert_eq!(named("data-testid=app-promo"), "[data-testid=\"app-promo\"]");
    // Names that others may have too say nothing.
    assert_eq!(named("class='modal open'"), "+js(rh-unlock-scroll)");
    assert_eq!(named("class='css-9d8f7 _3kqT9'"), "+js(rh-unlock-scroll)");
    let twice = plain(&format!("<p class='app-wall'>part of the page</p>{WALL}"));
    assert!(!offered(&twice.replace("id=wall", "")).contains(&".app-wall".to_string()));
}

#[test]
fn the_rules_offered_do_the_same_the_next_time() {
    for html in [page!("sheet-open").to_string(), plain(WALL), page!("touchmove-document").to_string()] {
        let rules = offered(&html);
        let mut e = engine();
        e.loader.overlay_sites = sites(&rules);
        let mut page = load(&mut e, &html);
        wait(&e, &mut page);
        assert!(reachable(&page) && !locked(&e, &page) && !e.touch_listeners(&page).0, "{rules:?}");
    }
}
