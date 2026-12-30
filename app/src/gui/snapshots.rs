//! Offscreen renders of the browser chrome and the internal pages (no
//! window needed). The PNGs land in `$TMPDIR/rabbithole-snapshots/` for
//! visual inspection; the tests also check a few pixels.

use std::path::PathBuf;
use std::sync::Arc;

use rabbithole_engine::gfx::{Canvas, Color};
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

use super::chrome::Action;
use super::content::{Frame, NodeDetails};
use super::omnibox;
use super::tab::Tab;
use super::{pages, App, GuiOptions, Panel, UiFocus};
use crate::bookmarks::Bookmarks;
use crate::history::History;
use crate::profile::Profile;
use crate::settings::Settings;

/// The chrome and page themes are process-wide: tests touching them run
/// one at a time.
static THEME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn lock() -> std::sync::MutexGuard<'static, ()> {
    THEME_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn out_dir() -> PathBuf {
    let d = std::env::temp_dir().join("rabbithole-snapshots");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn save_png(c: &Canvas, name: &str) -> PathBuf {
    let path = out_dir().join(name);
    let img = image::RgbaImage::from_raw(c.width, c.height, c.to_rgba8()).expect("buffer size");
    img.save(&path).expect("write png");
    path
}

pub(super) fn headless_app(tag: &str) -> App {
    let dir = std::env::temp_dir().join(format!("rh-snap-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile = Profile::at(&dir);
    let sink: super::content::Sink = Arc::new(|_, _, _| {});
    App::new(Vec::new(), GuiOptions { private: false, new_window: true, from_page: None }, profile, sink)
}

/// Render HTML with our engine into a canvas.
fn render_html(html: &str, url: &str, w: u32, h: u32) -> Canvas {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(html, Url::parse(url).unwrap(), Viewport { width: w as f32, height: h as f32 });
    engine.flush_display_list(&mut page);
    let mut canvas = Canvas::new(w, h);
    engine.render(&page, &mut canvas, 0.0, 0.0);
    canvas
}

pub(super) fn frame_from(canvas: &mut Canvas, content_h: f32) -> Frame {
    Frame {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        remote_revision: 0,
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        mattes: Default::default(),
        backdrop: Default::default(),
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
        unders: Default::default(),
        seq: 1,
        canvas: Arc::new(super::content::Pixels::from_canvas(canvas)),
        tiles: None,
        origin: (0.0, 0.0),
        scale: 1.0,
        scroll: (0.0, 0.0),
        content: (canvas.width as f32, content_h), min_scroll_x: 0.0,
        background: Color::WHITE,
        #[cfg(target_os = "android")]
        hold_scroll: false,
        #[cfg(target_os = "android")]
        remote_revision: 0,
        layers: Vec::new(), video: Vec::new(), raster_timing: None, scroll_containers: Arc::new(Vec::new()), touch_areas: Default::default(), blocked_buttons: Arc::new(Vec::new()),
    }
}

pub(super) fn tab(app: &mut App, title: &str, url: &str) -> usize {
    let id = app.next_tab_id;
    app.next_tab_id += 1;
    let mut t = Tab::new(id);
    t.title = title.into();
    let u = Url::parse(url).unwrap();
    t.current_url = Some(u.clone());
    t.history = vec![u];
    app.tabs.push(t);
    app.tabs.len() - 1
}

fn populate(app: &mut App) {
    tab(app, "Mail", "https://mail.example.org/inbox");
    app.tabs[0].pinned = true;
    tab(app, "Docs", "https://docs.example.org/");
    app.tabs[1].pinned = true;
    tab(app, "The Rust Programming Language", "https://doc.rust-lang.org/book/");
    let i = tab(app, "Loading page…", "http://insecure.example.com/");
    app.tabs[i].loading = Some(Url::parse("http://insecure.example.com/").unwrap());
    app.tabs[i].load_started = Some(std::time::Instant::now());
    tab(app, "RabbitHole settings", "about:settings");
    app.active = 2;
    app.url_field.set_text("https://doc.rust-lang.org/book/");
    app.bookmarks = Bookmarks::default();
    for (u, t) in [("https://www.rust-lang.org/", "Rust"), ("https://news.example.org/", "News"), ("https://github.com/", "GitHub"), ("https://en.wikipedia.org/", "Wikipedia")] {
        app.bookmarks.toggle(u, t);
    }
    app.settings.show_bookmarks_bar = true;
    let area = app.chrome().page_area();
    let mut page = render_html(&pages::settings_page(&Settings::default(), &[], "/home/user/Downloads", None, false, &pages::AdblockSection::default(), &pages::OverlaySection::default()), "about:settings", area.w as u32, area.h as u32);
    app.tabs[2].frame = Some(frame_from(&mut page, area.h * 2.0));
}

#[test]
fn mobile_layout_renders() {
    let _guard = lock();
    let mut app = headless_app("mobile");
    populate(&mut app);
    app.force_mobile = true;
    app.paint(1200, 800);
    save_png(&app.canvas, "chrome-mobile.png");
    let c = app.chrome();
    assert!(c.mobile && c.tab_bar().h == 0.0 && c.bottom_bar().h > 0.0);
    app.open_tabs_menu();
    assert!(app.menu.is_some());
    app.open_main_menu();
    app.paint(1200, 800);
    save_png(&app.canvas, "chrome-mobile-menu.png");
    // What is in the way of a page goes without scrolling the menu, on a
    // small phone too.
    app.paint(360, 640);
    app.open_main_menu();
    let menu = app.menu.as_ref().unwrap();
    let at = |a: Action| menu.items.iter().position(|i| i.action == a);
    assert!(menu.max_visible < menu.items.len() && at(Action::RemoveOverlays).unwrap() < menu.max_visible);
    assert!(at(Action::CycleTheme) < at(Action::RemoveOverlays) && at(Action::OpenInDefaultBrowser) > at(Action::Find));
    app.paint(360, 640);
    save_png(&app.canvas, "chrome-phone-menu.png");
}

#[test]
fn chrome_light_and_dark() {
    let _guard = lock();
    let mut app = headless_app("chrome");
    populate(&mut app);
    app.paint(1200, 800);
    let p = save_png(&app.canvas, "chrome-light.png");
    let chrome = app.chrome();
    // Tab strip background and the active tab.
    let bar = chrome.tab_bar();
    let px = |c: &Canvas, x: f32, y: f32| Color::from_u32(c.data[y as usize * c.width as usize + x as usize]);
    assert_eq!(px(&app.canvas, bar.right() - 5.0, 6.0), super::chrome::LIGHT.tab_bar_bg, "{}", p.display());
    let (rects, _) = chrome.tab_rects(&app.pinned_flags());
    assert_eq!(px(&app.canvas, rects[2].x + rects[2].w / 2.0, rects[2].bottom() - 2.0), super::chrome::LIGHT.chrome_bg);
    // Pinned tabs are narrow.
    assert!(rects[0].w < 50.0 && rects[2].w > 100.0);
    // The bookmarks bar is shown with the page below it.
    assert!(chrome.bookmarks_bar().h > 0.0);
    assert!(chrome.page_area().y >= chrome.bookmarks_bar().bottom());

    // Dark theme.
    app.settings.theme = crate::settings::ThemeChoice::Dark;
    app.apply_theme();
    app.paint(1200, 800);
    save_png(&app.canvas, "chrome-dark.png");
    assert_eq!(px(&app.canvas, bar.right() - 5.0, 6.0), super::chrome::DARK.tab_bar_bg);
    app.settings.theme = crate::settings::ThemeChoice::Light;
    app.apply_theme();
}

/// Every bar, list and notice on a phone and on a desktop, over a dark page in
/// the dark theme: none is left with a light surface.
#[test]
fn every_surface_is_dark_in_the_dark_theme() {
    let _guard = lock();
    let mut app = headless_app("dark-surfaces");
    app.settings.theme = crate::settings::ThemeChoice::Dark;
    app.apply_theme();
    populate(&mut app);
    app.tabs[2].frame.as_mut().unwrap().background = super::chrome::DARK.page_bg;
    let mut wrong = Vec::new();
    for mobile in [true, false] {
        app.force_mobile = mobile;
        let mut look = |app: &mut App, name: &str| {
            app.paint(1200, 800);
            save_png(&app.canvas, &format!("dark-{}-{name}.png", if mobile { "phone" } else { "desktop" }));
            // (Text and icons are light: a small part of the window.)
            let light = app.canvas.data.iter().filter(|&&p| { let c = Color::from_u32(p); c.r.min(c.g).min(c.b) > 0xa0 }).count();
            if light * 100 > app.canvas.data.len() * 6 { wrong.push(format!("{name} (phone: {mobile}): {} %", light * 100 / app.canvas.data.len())); }
        };
        look(&mut app, "plain");
        app.open_find();
        let i = app.active;
        app.tabs[i].find.field.set_text("theme");
        look(&mut app, "find");
        app.tabs[i].find.open = false;
        let mut field = super::TextBuffer::default();
        field.set_text("/home/user/Downloads/a.zip");
        field.select_all();
        let (reply, _answer) = std::sync::mpsc::channel();
        app.save_prompt = Some(super::SavePrompt { url: "https://example.com/a.zip".into(), field, reply });
        app.ui_focus = UiFocus::Prompt;
        look(&mut app, "prompt");
        app.save_prompt = None;
        app.ui_focus = UiFocus::Page;
        app.toasts = vec![("example.com says: a message".into(), std::time::Instant::now()), ("Downloaded a.zip".into(), std::time::Instant::now())];
        app.crash_banner = Some("report".into());
        look(&mut app, "notices");
        app.toasts.clear();
        app.crash_banner = None;
        app.downloads.items.push(super::downloads::DownloadItem::new(1, "u".into(), "a.bin".into(), "/tmp/a.bin".into(), Some(1000), true, Default::default()));
        app.downloads.get_mut(1).unwrap().done = 400;
        look(&mut app, "download");
        app.downloads.items.clear();
        app.ui_focus = UiFocus::Url;
        app.url_field.set_text("rust");
        app.url_field.select_all();
        app.suggestions = omnibox::suggest("rust", &app.history, &app.bookmarks, app.settings.search_engine, 8);
        app.suggestion_sel = Some(1);
        look(&mut app, "suggestions");
        app.suggestions.clear();
        app.ui_focus = UiFocus::Page;
        app.open_tabs_menu();
        look(&mut app, "tabs");
        app.open_main_menu();
        look(&mut app, "menu");
        app.menu = None;
        app.devtools_open = true;
        look(&mut app, "devtools");
        app.devtools_open = false;
    }
    app.settings.theme = crate::settings::ThemeChoice::Light;
    app.apply_theme();
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The system's mode counts while the setting says so.
#[test]
fn the_theme_follows_the_system_or_the_setting() {
    use crate::settings::ThemeChoice::{Dark, Light, System};
    let _guard = lock();
    let mut app = headless_app("theme");
    assert_eq!(app.settings.theme, System);
    app.set_os_dark(true);
    assert!(app.dark && app.content_settings().dark && pages::is_dark());
    for (next, dark) in [(Light, false), (Dark, true), (System, true)] {
        app.open_main_menu();
        assert!(app.menu.as_ref().unwrap().items.iter().any(|i| i.label.starts_with("Theme: ")));
        app.cycle_theme();
        assert_eq!((app.settings.theme, app.dark), (next, dark));
    }
    app.change_setting("theme", "light");
    app.set_os_dark(false);
    app.set_os_dark(true);
    assert!(!app.dark && app.os_dark, "the setting wins");
    app.change_setting("theme", "system");
    app.set_os_dark(false);
    assert!(!app.dark && !pages::is_dark());
}

/// Pages made in a content process only know what their document prefers.
#[test]
fn internal_pages_go_dark_by_themselves() {
    let _guard = lock();
    let row = |id: u64, state: &str, active: bool, failed: bool| pages::DownloadRow { id, url: "https://example.com/a.bin".into(), filename: "a.bin".into(), path: "/tmp/a.bin".into(), done: 400, total: Some(1000), state: state.into(), active, resumable: true, finished: !active && !failed, failed, paused: false, speed: active.then_some(1000) };
    let rows = [row(1, "Downloading", true, false), row(2, "Finished", false, false), row(3, "Failed", false, true)];
    for (name, html) in [
        ("error", pages::error_page("https://nowhere.invalid/", "I/O error: failed to lookup address information")),
        ("text", pages::text_page("https://example.com/", "text")),
    ] {
        for (dark, expected) in [(false, "#f7fbfc"), (true, "#090f19")] {
            let mut engine = Engine::new_bundled_fonts_only();
            engine.set_prefers_dark(dark);
            let mut page = engine.load_html(&html, Url::parse("about:blank").unwrap(), Viewport { width: 400.0, height: 700.0 });
            engine.flush_display_list(&mut page);
            let mut canvas = Canvas::new(400, 700);
            engine.render(&page, &mut canvas, 0.0, 0.0);
            save_png(&canvas, &format!("{}-page-{name}.png", if dark { "dark" } else { "light" }));
            assert_eq!(format!("#{:06x}", canvas.data[400 * 690 + 3] & 0xff_ffff), expected);
        }
    }
    // The list of downloads is made by the window, which knows the theme.
    pages::set_dark(true);
    let html = pages::downloads_page(&rows, "/home/user/Downloads", true);
    pages::set_dark(false);
    let canvas = render_html(&html, "about:downloads", 400, 700);
    save_png(&canvas, "dark-page-downloads.png");
    assert_eq!(canvas.data[400 * 690 + 3] & 0xff_ffff, 0x090f19);
}

#[test]
fn omnibox_suggestions_and_menus() {
    let _guard = lock();
    let mut app = headless_app("omnibox");
    populate(&mut app);
    let mut h = History::default();
    for (u, t) in [("https://github.com/rust-lang/rust", "rust-lang/rust"), ("https://github.com/", "GitHub"), ("https://gitlab.com/", "GitLab")] {
        h.add(u, t);
    }
    app.history = h;
    app.ui_focus = UiFocus::Url;
    app.url_field.set_text("git");
    app.suggestions = omnibox::suggest("git", &app.history, &app.bookmarks, app.settings.search_engine, 8);
    app.suggestion_sel = Some(1);
    app.paint(1200, 800);
    save_png(&app.canvas, "omnibox.png");
    assert!(app.suggestions.len() >= 3);
    // Context menu over the page.
    app.ui_focus = UiFocus::Page;
    app.suggestions.clear();
    app.open_context_menu(Some(Url::parse("https://example.com/a").unwrap()), Some(Url::parse("https://example.com/i.png").unwrap()), true, 400.0, 300.0);
    app.paint(1200, 800);
    save_png(&app.canvas, "context-menu.png");
    let m = app.context_menu.as_ref().unwrap();
    assert!(m.items.iter().any(|i| i.label == "Save image as…"));
    assert!(m.items.iter().any(|i| i.label == "Inspect"));
}

#[test]
fn devtools_panels() {
    let _guard = lock();
    let mut app = headless_app("devtools");
    populate(&mut app);
    app.settings.show_bookmarks_bar = false;
    app.devtools_open = true;
    let t = &mut app.tabs[2];
    t.console.push("log", "hello from the page");
    t.console.push("error", "TypeError: x is undefined");
    t.console.push("input", "> 1 + 1");
    t.console.push("result", "2");
    app.panel = Panel::Console;
    app.paint(1200, 800);
    save_png(&app.canvas, "devtools-console.png");
    // Elements.
    let t = &mut app.tabs[2];
    t.inspector.dom = (0..12)
        .map(|i| super::content::DomRow { node: i, depth: i % 4, label: if i % 3 == 2 { "\"some text\"".into() } else { format!("<div class=\"c{i}\">") }, is_text: i % 3 == 2 })
        .collect();
    t.inspector.selected = Some(3);
    t.inspector.details = NodeDetails {
        node: Some(3),
        styles: vec![("display".into(), "block".into()), ("color".into(), "rgb(32, 33, 36)".into()), ("font-size".into(), "16px".into())],
        attrs: vec![("class".into(), "c3".into())],
    };
    app.panel = Panel::Elements;
    app.paint(1200, 800);
    save_png(&app.canvas, "devtools-elements.png");
    // Network.
    let t = &mut app.tabs[2];
    for (i, (path, status, dest)) in [("/book/", 200, rabbithole_engine::net::Destination::Document), ("/book/style.css", 200, rabbithole_engine::net::Destination::Style), ("/missing.js", 404, rabbithole_engine::net::Destination::Script)].iter().enumerate() {
        t.log_request(rabbithole_engine::net::NetEvent {
            method: "GET".into(),
            url: Url::parse(&format!("https://doc.rust-lang.org{path}")).unwrap(),
            dest: *dest,
            status: Some(*status),
            content_type: "text/html".into(),
            size: Some(1000 * (i as u64 + 1)),
            duration: std::time::Duration::from_millis(40 + i as u64 * 10),
            error: None,
        });
    }
    app.panel = Panel::Network;
    app.paint(1200, 800);
    save_png(&app.canvas, "devtools-network.png");
    assert_eq!(super::console::resource_type(&app.tabs[2].inspector.network[1]), "stylesheet");
}

#[test]
fn cookie_menu_and_indicator() {
    let _guard = lock();
    let mut app = headless_app("cookies");
    populate(&mut app);
    app.settings.cookie_consent = crate::autocookies::ConsentMode::Reject;
    let ev = crate::autocookies::ConsentEvent {
        host: "doc.rust-lang.org".into(),
        url: "https://doc.rust-lang.org/book/".into(),
        outcome: rabbithole_engine::consent::ConsentOutcome::Rejected,
        choice: rabbithole_engine::consent::Choice::Reject,
        button: "Reject all".into(),
        vendor: Some("OneTrust".into()),
        in_frame: false,
        steps: vec!["Reject all".into()],
    };
    app.tabs[2].consent = Some((ev, std::time::Instant::now()));
    let chrome = app.chrome();
    assert!(chrome.consent_icon);
    assert!(chrome.url_text().right() <= chrome.consent_icon_rect().x);
    // Hover the indicator: tooltip in the status bar.
    let r = chrome.consent_icon_rect();
    app.cursor = winit::dpi::PhysicalPosition::new((r.x + r.w / 2.0) as f64, (r.y + r.h / 2.0) as f64);
    assert!(app.consent_tooltip().unwrap().contains("rejected automatically"));
    app.paint(1200, 800);
    let p = save_png(&app.canvas, "cookie-indicator.png");
    // The badge is painted (cookie colour inside the icon rect).
    let mut found = false;
    for y in r.y as usize..(r.y + r.h) as usize {
        for x in r.x as usize..(r.x + r.w) as usize {
            let c = Color::from_u32(app.canvas.data[y * app.canvas.width as usize + x]);
            if c.r == 0xd4 && c.g == 0x9a && c.b == 0x4f {
                found = true;
            }
        }
    }
    assert!(found, "cookie icon not painted: {}", p.display());
    // The main menu shows the current mode and the log entry.
    app.open_main_menu();
    app.paint(1200, 800);
    save_png(&app.canvas, "menu-cookies.png");
    let m = app.menu.as_ref().unwrap();
    assert!(m.items.iter().any(|i| i.label == "Cookie dialogs: Auto-reject"));
    assert!(m.items.iter().any(|i| i.label == "Handled cookie dialogs…"));
    assert!(m.items.len() <= m.max_visible, "menu fits without scrolling");
    assert!(m.rect.bottom() <= 800.0 && m.rect.y >= 0.0);
    // Nor with what there is to say of an overlay that was removed.
    let idx = app.active;
    app.tabs[idx].state.overlays_removed = true;
    app.open_main_menu();
    let m = app.menu.as_ref().unwrap();
    assert!(m.items.len() <= m.max_visible && m.rect.y >= 0.0 && m.rect.bottom() <= 800.0, "{} rows, {:?}", m.items.len(), m.rect);
    app.menu = None;
}

#[test]
fn about_pages_render() {
    let _guard = lock();
    let mut h = History::default();
    h.add("https://www.rust-lang.org/", "Rust Programming Language");
    h.add("https://en.wikipedia.org/wiki/Rabbit", "Rabbit - Wikipedia");
    let mut b = Bookmarks::default();
    b.toggle("https://www.rust-lang.org/", "Rust");
    b.items.push(crate::bookmarks::Bookmark { url: "https://docs.example.org/".into(), title: "Docs".into(), folder: "Work".into() });
    let rows = vec![
        pages::DownloadRow { id: 1, url: "https://example.org/big.iso".into(), filename: "big.iso".into(), path: "/home/user/Downloads/big.iso".into(), done: 400 << 20, total: Some(1 << 30), state: "Downloading".into(), active: true, paused: false, resumable: true, finished: false, failed: false, speed: Some(5 << 20) },
        pages::DownloadRow { id: 2, url: "https://example.org/doc.pdf".into(), filename: "doc.pdf".into(), path: "/home/user/Downloads/doc.pdf".into(), done: 2 << 20, total: Some(2 << 20), state: "Completed".into(), active: false, paused: false, resumable: false, finished: true, failed: false, speed: None },
    ];
    let sites = vec![pages::SiteData { host: "example.org".into(), cookies: 3, zoom: Some(1.25), ..Default::default() }];
    let mut ac = crate::autocookies::AutoCookies::default();
    for (host, outcome, button, vendor, t) in [
        ("www.bbc.example", rabbithole_engine::consent::ConsentOutcome::Rejected, "Reject additional cookies", "generic", 1_762_850_000u64),
        ("elpais.example", rabbithole_engine::consent::ConsentOutcome::Rejected, "Rechazar todo", "Didomi", 1_762_853_600),
        ("www.spiegel.example", rabbithole_engine::consent::ConsentOutcome::NoButton, "", "Sourcepoint", 1_762_857_200),
        ("www.lemonde.example", rabbithole_engine::consent::ConsentOutcome::Accepted, "Tout accepter", "", 1_762_860_800),
    ] {
        let ev = crate::autocookies::ConsentEvent { host: host.into(), url: format!("https://{host}/"), outcome, choice: rabbithole_engine::consent::Choice::Reject, button: button.into(), vendor: Some(vendor.into()).filter(|v: &String| !v.is_empty()), in_frame: false, steps: vec![] };
        ac.record(&ev, t);
    }
    ac.set_rule("spiegel.example", Some(crate::autocookies::SiteRule::Accept));
    ac.set_rule("bank.example", Some(crate::autocookies::SiteRule::Never));
    let cases: Vec<(&str, String)> = vec![
        ("about-autocookies.png", pages::autocookies_page(&ac, crate::autocookies::ConsentMode::Reject, "", None, false)),
        ("about-autocookies-search.png", pages::autocookies_page(&ac, crate::autocookies::ConsentMode::Reject, "rechazar", Some("elpais.example: Always reject"), false)),
        ("about-settings.png", pages::settings_page(&Settings::default(), &sites, "/home/user/Downloads", None, false, &pages::AdblockSection::default(), &pages::OverlaySection::default())),
        ("about-history.png", pages::history_page(&h, "")),
        ("about-bookmarks.png", pages::bookmarks_page(&b, None, true, None)),
        ("about-downloads.png", pages::downloads_page(&rows, "/home/user/Downloads", false)),
        ("error-dns.png", pages::error_page("https://nowhere.invalid/", "I/O error: failed to lookup address information: Name or service not known")),
        ("error-tls.png", pages::error_page("https://expired.example.com/", "I/O error: invalid peer certificate: Expired")),
        ("error-offline.png", pages::error_page("https://example.com/", "I/O error: Network is unreachable (os error 101)")),
        ("error-blocked.png", pages::error_page("https://ads.tracker.example/", "blocked ad/tracker host: ads.tracker.example")),
        ("error-404.png", pages::error_page("https://example.com/missing", "HTTP error 404")),
    ];
    for (name, html) in cases {
        let c = render_html(&html, "about:blank", 1000, 760);
        let path = save_png(&c, name);
        // Not blank: several colours present.
        let mut colours = std::collections::HashSet::new();
        for p in c.data.iter().step_by(97) {
            colours.insert(*p);
        }
        assert!(colours.len() > 5, "{} looks blank", path.display());
    }
    // Dark variant of the settings page.
    pages::set_dark(true);
    let html = pages::settings_page(&Settings::default(), &sites, "/home/user/Downloads", None, false, &pages::AdblockSection::default(), &pages::OverlaySection::default());
    pages::set_dark(false);
    let c = render_html(&html, "about:blank", 1000, 760);
    save_png(&c, "about-settings-dark.png");
    let bg = Color::from_u32(c.data[c.width as usize * 700 + 5]);
    assert!(bg.r < 0x40, "dark background: {bg:?}");
}

#[test]
fn renderer_changes_drop_the_previous_surface_and_input_before_the_first_frame() {
    use super::content::{FromContent, PageState};
    use super::{MouseButton, MouseDown};

    let _guard = lock();
    for restart in [false, true] {
        let mut app = headless_app(if restart { "renderer-restart" } else { "renderer-swap" });
        let idx = app.insert_tab_for(0, None);
        let first = Url::parse("about:blank").unwrap();
        let second = Url::parse("about:blank#second").unwrap();
        let marker = Color::rgb(11, 208, 157);
        let mut canvas = Canvas::new(1200, 900);
        canvas.clear(marker);
        let frame = frame_from(&mut canvas, 1400.0);
        let tab = &mut app.tabs[idx];
        let (id, epoch) = (tab.id, tab.content.as_ref().unwrap().epoch);
        tab.new_document();
        tab.push_history(first.clone());
        tab.push_history(second.clone());
        tab.current_url = Some(second.clone());
        tab.frame = Some(frame.clone());
        tab.scroll = (0.0, 30.0);
        tab.state = PageState { editing: true, focused: true, wheel_blocking: true, ..Default::default() };
        tab.cursor = "pointer";
        tab.hover_link = Some(second.clone());
        tab.find.count = 4;
        tab.console.push("log", "previous page");

        assert!(app.ensure_process(idx, None));
        app.go_history_tab(idx, -1);
        assert!(app.tabs[idx].same_document_entry(1));
        assert!(app.tabs[idx].state.editing);
        app.paint(1200, 800);
        let center = 400 * 1200 + 600;
        assert_eq!(app.canvas.data[center], marker.to_u32());
        app.mouse_down = Some(MouseDown { button: MouseButton::Left, pos: app.cursor, on_page: true });
        app.pending_search = true;
        app.open_context_menu(Some(second.clone()), None, false, 40.0, 150.0);
        app.open_select_dropdown(1, vec![("old option".into(), true, false)], app.chrome().page_area());
        if restart {
            app.restart_content(idx, "test recovery");
        } else {
            assert!(app.ensure_process(idx, Some("https://next.test".into())));
        }
        // A late frame or input hint from the old worker cannot revive it.
        app.on_content(None, id, epoch, FromContent::Frame(frame));
        app.on_content(None, id, epoch, FromContent::Hover { cursor: "text", link: Some(second.clone()) });
        let tab = &app.tabs[idx];
        assert_ne!(tab.content.as_ref().unwrap().epoch, epoch);
        assert!(tab.frame.is_none());
        assert_eq!(tab.scroll, (0.0, 0.0));
        assert_eq!(tab.state, PageState::default());
        assert_eq!(tab.cursor, "default");
        assert!(tab.hover_link.is_none() && tab.console.is_empty() && tab.find.count == 0);
        assert!(!tab.same_document_entry(1));
        assert_eq!(tab.history, [first, second]);
        assert!(app.mouse_down.is_none() && !app.pending_search);
        assert!(app.context_menu.is_none() && app.dropdown.is_none());
        app.paint(1200, 800);
        assert_ne!(app.canvas.data[center], marker.to_u32());
        // The new renderer can use document number one again without
        // inheriting any same-document history from the previous worker.
        let tab = &mut app.tabs[idx];
        tab.new_document();
        tab.replace_history(Url::parse("about:home").unwrap());
        assert!(!tab.same_document_entry(1));
    }
}

#[test]
fn discarding_a_background_renderer_only_retires_its_own_page() {
    let _guard = lock();
    let mut app = headless_app("discard-background");
    let foreground = tab(&mut app, "Current", "about:blank");
    let background = tab(&mut app, "Reading", "about:home");
    app.tabs[foreground].state.editing = true;
    app.pending_search = true;
    app.open_context_menu(None, None, true, 50.0, 100.0);
    let old = &mut app.tabs[background];
    old.state.editing = true;
    old.scroll = (0.0, 123.0);
    old.frame = Some(frame_from(&mut Canvas::new(8, 8), 500.0));
    app.discard_tab(background);
    let old = &app.tabs[background];
    assert!(old.discarded && old.frame.is_none() && !old.state.editing);
    assert_eq!(old.restore_scroll, Some((0.0, 123.0)));
    assert_eq!(old.title, "Reading");
    assert_eq!(old.display_url(), "about:home");
    assert!(app.pending_search && app.context_menu.is_some() && app.tabs[foreground].state.editing);
}

#[test]
fn repeated_startup_panic_restores_history_without_visiting_the_page_or_launch_link() {
    let _guard = lock();
    let _renderers = super::content::StandInRenderers::new();
    let mut app = headless_app("park-session");
    app.options.new_window = false;
    app.settings.restore_session = false;
    app.settings.homepage = "https://home.test/".into();
    let mut previous = crate::profile::Session::from_urls(&["https://a.test/", "https://b.test/"], 1);
    previous.tabs[0].pinned = true;
    previous.tabs[1].history.push("https://b.test/other".into());
    previous.tabs[1].index = 1;
    previous.tabs[1].title = "Saved".into();
    previous.save(&app.profile.session_path());
    app.launch_url = Some("https://user:pass@incoming.test/".into());
    app.park_recovered_session(vec!["https://queued.test/".into(), "javascript:void(0)".into()]);
    assert!(app.launch_url.is_none());
    assert_eq!(app.tabs.len(), 5);
    assert_eq!(app.active, 4);
    assert!(app.tabs[0].pinned);
    assert_eq!(app.tabs[1].title, "Saved");
    assert_eq!(app.tabs[1].display_url(), "https://b.test/other");
    assert_eq!(app.tabs[1].history.len(), 2);
    assert_eq!(app.tabs[2].display_url(), "https://incoming.test/");
    assert_eq!(app.tabs[3].display_url(), "https://queued.test/");
    assert!(app.tabs[..4].iter().all(|t| t.discarded && t.content.is_none() && t.loading.is_none()));
    assert_eq!(app.tabs[4].loading.as_ref().unwrap().to_string(), "about:home");
    assert_eq!(crate::profile::Session::load(&app.profile.session_path()), previous);
    app.activate_tab(1);
    assert!(app.tabs[1].content.is_some());
}

#[test]
fn parked_session_reuses_an_existing_internal_home() {
    let _guard = lock();
    let _renderers = super::content::StandInRenderers::new();
    let mut app = headless_app("park-home");
    crate::profile::Session::from_urls(&["about:home", "https://a.test/"], 1).save(&app.profile.session_path());
    app.park_recovered_session(Vec::new());
    assert_eq!(app.tabs.len(), 2);
    assert_eq!(app.active, 0);
    assert!(app.tabs[0].content.is_some());
    assert!(app.tabs[1].discarded && app.tabs[1].content.is_none());
}

#[test]
fn session_restore_loads_only_the_active_tab() {
    let _guard = lock();
    let dir = std::env::temp_dir().join(format!("rh-snap-lazy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile = Profile::at(&dir);
    let tabs: Vec<crate::profile::SessionTab> = ["a", "b", "c"]
        .iter()
        .map(|n| crate::profile::SessionTab { history: vec![format!("https://{n}.example.test/")], index: 0, pinned: false, title: format!("Tab {n}"), ..Default::default() })
        .collect();
    crate::profile::Session { tabs, active: 1 }.save(&profile.session_path());
    let sink: super::content::Sink = Arc::new(|_, _, _| {});
    let mut app = App::new(Vec::new(), GuiOptions { private: false, new_window: false, from_page: None }, profile, sink);
    app.settings.restore_session = true;
    app.open_initial_tabs();
    assert_eq!(app.tabs.len(), 3);
    assert_eq!(app.active, 1);
    // One content thread, one load.
    assert_eq!(app.next_epoch, 2);
    assert_eq!(app.tabs.iter().filter(|t| t.content.is_some()).count(), 1);
    assert_eq!(app.tabs.iter().filter(|t| t.loading.is_some()).count(), 1);
    assert!(app.tabs[1].loading.is_some());
    assert!(app.tabs[0].discarded && app.tabs[2].discarded);
    // Discarded tabs keep their title and URL for the strip and the session.
    assert_eq!(app.tabs[2].title, "Tab c");
    assert_eq!(app.tabs[2].display_url(), "https://c.example.test/");
    assert_eq!(app.current_session().tabs.len(), 3);
    // Activating one loads it.
    app.activate_tab(2);
    assert!(!app.tabs[2].discarded && app.tabs[2].content.is_some());
    assert!(app.tabs[2].loading.as_ref().is_some_and(|u| u.to_string() == "https://c.example.test/"));
    assert_eq!(app.next_epoch, 3);
    assert!(app.tabs[0].content.is_none());
    // Discarding frees the thread and keeps the session entry.
    app.tabs[1].scroll = (0.0, 300.0);
    app.discard_tab(1);
    assert_eq!(app.tabs[1].restore_scroll, Some((0.0, 300.0)));
    // The discarded tab has no document: its scroll is zero, so the reload
    // cannot mistake it for a manual scroll, and a second discard before
    // the reload finished keeps the pending restore.
    assert_eq!(app.tabs[1].scroll, (0.0, 0.0));
    app.tabs[1].discarded = false;
    app.discard_tab(1);
    assert_eq!(app.tabs[1].restore_scroll, Some((0.0, 300.0)));
    assert!(app.tabs[1].discarded && app.tabs[1].content.is_none() && app.tabs[1].loading.is_none());
    assert_eq!(app.current_session().tabs.len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crash_page_startup_failure_can_reload_the_initial_url() {
    use super::content::FromContent;
    let _guard = lock();
    let mut app = headless_app("crash-page-startup");
    let url = "data:text/html,retry";
    let idx = app.new_tab(Some(url), false);
    let id = app.tabs[idx].id;
    let first = app.tabs[idx].content.as_ref().unwrap().epoch;
    assert!(app.tabs[idx].current_url.is_none());
    let failed = || FromContent::Crashed("could not start renderer".into());
    app.on_content(None, id, first, failed());
    let replacement = app.tabs[idx].content.as_ref().unwrap().epoch;
    assert_ne!(first, replacement);
    let next = app.next_epoch;
    app.on_content(None, id, replacement, failed());
    assert_eq!(app.next_epoch, next);
    assert!(app.tabs[idx].discarded && app.tabs[idx].content.is_none());
    assert!(!app.tabs[idx].is_loading());
    assert_eq!(app.url_field.text, url);
    assert!(app.status.as_ref().is_some_and(|(msg, _)| msg.contains("Use Reload")));
    app.reload(false);
    assert!(!app.tabs[idx].discarded);
    assert_eq!(app.tabs[idx].content.as_ref().unwrap().epoch, next);
    assert_eq!(app.tabs[idx].loading.as_ref().unwrap().to_string(), url);
    app.on_content(None, id, replacement, failed());
    assert_eq!(app.tabs[idx].content.as_ref().unwrap().epoch, next);
}

#[test]
fn a_tile_frame_is_taken_by_the_tab_and_painted_like_the_same_frame_as_a_canvas() {
    use super::content::{FromContent, LayerInfo, LayerTree, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
    let _guard = lock();
    let mut app = headless_app("tile-frame");
    let idx = app.new_tab(Some("about:blank"), false);
    app.active = idx;
    let id = app.tabs[idx].id;
    let epoch = app.tabs[idx].content.as_ref().unwrap().epoch;
    let (w, h) = (700u32, 500u32);
    let tree = Arc::new(LayerTree { layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (w, h), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }], scale: 1.0, background: Color::WHITE });
    let tiled = |gens: [u64; 6]| {
        let mut updates = Vec::new();
        for r in 0..2 {
            for c in 0..3 {
                let n = (r * 3 + c) as usize;
                updates.push(TileUpdate { key: TileKey { layer: 0, col: c, row: r }, gen: gens[n], data: TileData::Solid(0x0010_2030 + gens[n] as u32 * 0x0001_0305), patch: None });
            }
        }
        let mut f = frame_from(&mut Canvas::new(1, 1), h as f32 * 3.0);
        f.canvas = Arc::new(super::content::Pixels::default());
        f.content = (w as f32, h as f32 * 3.0);
        f.tiles = Some(TiledFrame::new(tree.clone(), updates));
        f
    };
    let first = tiled([1, 2, 3, 4, 5, 6]);
    app.on_content(None, id, epoch, FromContent::Frame(first.clone()));
    assert_eq!(app.tabs[idx].tile_store.totals.changed, 6);
    app.paint(1200, 800);
    // The page's part of the window (the chrome around it has animations of its own).
    let page_px = |app: &App| {
        let a = app.chrome().page_area();
        let mut v = Vec::new();
        for y in (a.y as usize)..((a.y + a.h) as usize).min(app.canvas.height as usize) {
            let row = y * app.canvas.width as usize;
            v.extend_from_slice(&app.canvas.data[row + a.x as usize..row + ((a.x + a.w) as usize).min(app.canvas.width as usize)]);
        }
        v
    };
    let tiled_px = page_px(&app);
    // The same frame sent as a canvas paints the same window.
    app.on_content(None, id, epoch, FromContent::Frame(first.flattened()));
    assert!(app.tabs[idx].frame.as_ref().unwrap().tiles.is_none());
    app.paint(1200, 800);
    assert!(page_px(&app) == tiled_px, "a tile frame and its canvas paint the same pixels");
    // One tile changes: the store reports exactly it, and the damage is its rectangle.
    app.on_content(None, id, epoch, FromContent::Frame(first.clone()));
    app.paint(1200, 800);
    let second = tiled([1, 2, 3, 4, 9, 6]);
    app.on_content(None, id, epoch, FromContent::Frame(second));
    let t = &app.tabs[idx];
    assert_eq!((t.tile_store.totals.changed, t.tile_store.totals.unchanged), (6 + 6 + 1, 5));
    assert!(!t.tile_damage.full && t.tile_damage.rects == vec![(256, 256, 512, 512)], "{:?}", t.tile_damage);
    app.paint(1200, 800);
    assert!(page_px(&app) != tiled_px, "the changed tile shows");
}

#[test]
fn crash_page_paint_allows_recovery_from_a_later_failure() {
    use super::content::FromContent;
    let _guard = lock();
    let mut app = headless_app("crash-page-painted");
    let url = Url::parse("about:version").unwrap();
    let idx = app.new_tab(Some(&url.to_string()), false);
    let id = app.tabs[idx].id;
    let first = app.tabs[idx].content.as_ref().unwrap().epoch;
    app.on_content(None, id, first, FromContent::Crashed("first failure".into()));
    let replacement = app.tabs[idx].content.as_ref().unwrap();
    assert_eq!(replacement.recovery_url.as_ref(), Some(&url));
    let epoch = replacement.epoch;
    app.on_content(None, id, epoch, FromContent::Committed {
        load: 0, url,
        title: "This tab crashed".into(),
        push_history: false, source: Default::default(), opaque: false,
    });
    let frame = frame_from(&mut Canvas::new(1, 1), 1.0);
    app.on_content(None, id, epoch, FromContent::Frame(frame));
    let next = app.next_epoch;
    app.on_content(None, id, epoch, FromContent::Crashed("later failure".into()));
    assert_eq!(app.tabs[idx].content.as_ref().unwrap().epoch, next);
}

#[test]
fn crash_notice_and_toolbar_are_reused_without_changing_pixels() {
    let _guard = lock();
    let mut app = headless_app("notice");
    populate(&mut app);
    app.force_mobile = true;
    app.crash_banner = Some("report".into());
    app.paint(1200, 800);
    let first = app.canvas.data.clone();
    let (bar, _, _) = app.crash_bar().expect("banner shown");
    assert!(app.chrome().toolbar().intersect(&bar).is_empty(), "the notice sits below the toolbar");
    assert!(app.notice_cache.holds() && app.toolbar_cache.holds(), "a notice no longer disables the toolbar rows");
    // The second paint restores both saved bands: same pixels.
    app.paint(1200, 800);
    assert!(app.canvas.data == first, "reused rows match a fresh paint");
    // Another notice text draws again.
    app.crash_banner = None;
    app.paint(1200, 800);
    assert!(app.canvas.data != first);
}

#[test]
fn a_page_process_notice_stands_on_the_color_its_text_is_made_for() {
    let _guard = lock();
    let mut app = headless_app("process-notice");
    let idx = tab(&mut app, "Stopped", "about:blank");
    app.active = idx;
    app.tabs[idx].frame = None;
    app.tabs[idx].isolation_notice = Some(crate::gui::site_navigation::Notice::Redirects);
    app.paint(1200, 800);
    let area = app.chrome().page_area();
    let corner = app.canvas.data[(area.bottom() as usize - 4) * 1200 + area.x as usize + 4];
    // On Android the area waits for a page in the launch screen's dark color.
    assert_eq!(corner, crate::gui::chrome::pal().chrome_bg.to_u32());
}

#[test]
fn hiding_the_app_keeps_background_tabs_and_only_pressure_discards_them() {
    let _guard = lock();
    let mut app = headless_app("trim-policy");
    let background = tab(&mut app, "Reading", "about:home");
    let active = tab(&mut app, "Current", "about:blank");
    app.active = active;
    let live = |app: &App, i: usize| !app.tabs[i].discarded;
    // Background tab with a thread-less stand-in is already "live" in the
    // sense of not discarded; the hide path must not change that.
    app.tabs[background].scroll = (0.0, 40.0);
    app.tabs[background].frame = Some(frame_from(&mut Canvas::new(8, 8), 500.0));
    app.release_for_background();
    assert!(live(&app, background) && live(&app, active));
    assert_eq!(app.tabs[background].scroll, (0.0, 40.0));
    assert!(app.tabs[background].frame.as_ref().is_some_and(|f| f.canvas.width == 0), "UI buffers are dropped");
    // UI_HIDDEN: caches only.
    app.apply_trim(20);
    assert!(live(&app, background) && live(&app, active));
    // Real pressure: background tabs go, the active one stays.
    app.apply_trim(40);
    assert!(app.tabs[background].discarded && live(&app, active));
    assert_eq!(app.tabs[background].restore_scroll, Some((0.0, 40.0)));
    // COMPLETE while hidden also drops the active tab.
    assert!(app.is_backgrounded());
    app.apply_trim(80);
    assert!(app.tabs[active].discarded);
}

/// On Android the browser may hold only so many tiles of a renderer process,
/// whose tabs share them: a tab out of view keeps one picture of what it
/// showed, and shows that when it comes back, until its page has painted.
#[test]
fn a_tab_out_of_view_keeps_one_picture_and_no_tiles() {
    use crate::gui::content::tiles::{LayerInfo, LayerTree, TileBuf, TileData, TileKey, TileUpdate, TiledFrame, TILE_PIXELS};
    use crate::gui::content::{FromContent, Pixels, TileLayerKind};
    let _guard = lock();
    let mut app = headless_app("rest-hidden");
    let (one, two) = (app.new_tab(Some("data:text/html,x"), false), app.new_tab(Some("data:text/html,y"), true));
    app.activate_tab(one);
    let area = app.chrome().page_area();
    let (aw, ah) = (area.w as u32, area.h as u32);
    let page = |seed: u32| {
        let (w, h) = (aw, ah * 3);
        let tree = Arc::new(LayerTree { layers: vec![LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (w, h), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None }], scale: 1.0, background: Color::WHITE });
        let updates = (0..h.div_ceil(256)).flat_map(|row| (0..w.div_ceil(256)).map(move |col| (row, col))).map(|(row, col)| {
            let color = |i: u32| 0xff00_0000 | (i / 256 + row * 256 + col * 31 + seed) * 7919 % 0xff_ffff;
            TileUpdate { key: TileKey { layer: 0, col: col as i32, row: row as i32 }, gen: 1 + seed as u64, data: TileData::Pixels(TileBuf::owned(Arc::new((0..TILE_PIXELS as u32).map(color).collect())).unwrap()), patch: None }
        }).collect();
        let mut f = frame_from(&mut Canvas::new(1, 1), h as f32);
        f.canvas = Arc::new(Pixels::none());
        f.tiles = Some(TiledFrame::new(tree, updates));
        f
    };
    let show = |app: &mut App| {
        app.paint(1200, 800);
        app.canvas.data.chunks(1200).skip(area.y as usize).take(ah as usize).flatten().copied().collect::<Vec<u32>>()
    };
    let bytes = |app: &App, i: usize| app.tabs[i].frame.as_ref().map_or(0, |f| f.pixel_bytes());
    let send = |app: &mut App, i: usize, f| {
        let (id, epoch) = (app.tabs[i].id, app.tabs[i].content.as_ref().unwrap().epoch);
        app.on_content(None, id, epoch, FromContent::Frame(f));
    };
    let picture = (aw * ah * 4) as usize;
    send(&mut app, one, page(1));
    app.tabs[one].scroll = (0.0, 333.0);
    let before = show(&mut app);
    assert!(bytes(&app, one) > 2 * picture, "the tab in front has its tiles");
    let packed = |app: &App| app.tabs[one].packed.as_ref().map(|p| p.bytes());
    app.activate_tab(two);
    app.pack_tab(one);
    assert!(app.tabs[one].frame.as_ref().unwrap().tiles.is_none());
    assert!(bytes(&app, one) == 0 && packed(&app).is_some_and(|b| b < picture), "only what it showed");
    // One it had painted before it heard that it is hidden.
    for seed in [2, 1] {
        send(&mut app, one, page(seed));
        assert!(packed(&app).is_none(), "the picture before is of no use");
        assert!(app.pack_resting_tabs().is_some(), "a frame that comes late is packed too");
        app.pack_tab(one);
        assert!(bytes(&app, one) == 0 && packed(&app).is_some());
    }
    app.activate_tab(one);
    assert_eq!(bytes(&app, one), picture);
    assert!(show(&mut app) == before, "back, before the page has painted");
    send(&mut app, one, page(1));
    assert!(bytes(&app, one) > 2 * picture && show(&mut app) == before, "and after");
}

/// Android can take the window before the app hears that it goes out of view. The
/// window then gives an error code for its size, which has to stop nothing.
#[test]
fn hiding_the_app_after_its_window_has_gone_keeps_the_picture() {
    let _guard = lock();
    let mut app = headless_app("window-gone");
    app.force_mobile = true;
    let idx = app.new_tab(Some("data:text/html,x"), false);
    app.active = idx;
    let area = app.chrome().page_area();
    let (w, h) = (area.w as u32, area.h as u32);
    for gone in [-19i32 as u32, -22i32 as u32, 0] {
        app.tabs[idx].frame = Some(frame_from(&mut Canvas::new(w, h * 3), h as f32 * 3.0));
        app.tabs[idx].kept = false;
        app.paint(1200, 800);
        let size = std::mem::replace(&mut app.windowless_size, winit::dpi::PhysicalSize::new(gone, gone));
        app.release_for_background();
        assert_eq!(app.tabs[idx].frame.as_ref().unwrap().canvas_size(), (w, h), "as it was last shown");
        app.windowless_size = size;
    }
}

/// The page paints anew when the app comes back, but its thread can be busy
/// then: until it has, the window shows what it showed before.
#[test]
fn the_page_in_front_keeps_its_picture_while_the_app_is_hidden() {
    use crate::gui::content::FromContent;
    let _guard = lock();
    let mut app = headless_app("keep-picture");
    let idx = app.new_tab(Some("data:text/html,x"), false);
    app.active = idx;
    let area = app.chrome().page_area();
    let (aw, ah) = (area.w as u32, area.h as u32);
    // A page of rows of many colors, painted far beyond the window, scrolled.
    let page = |seed: u32| {
        let mut c = Canvas::new(aw, ah * 3);
        for (i, px) in c.data.iter_mut().enumerate() { *px = 0xff00_0000 | (i as u32 / aw + seed) * 7919 % 0xff_ffff; }
        frame_from(&mut c, ah as f32 * 3.0)
    };
    // What the window shows, without the bars around the page (the loading line moves with time).
    let show = |app: &mut App| {
        app.paint(1200, 800);
        app.canvas.data.chunks(1200).skip(area.y as usize).take(ah as usize).flatten().copied().collect::<Vec<u32>>()
    };
    let same = |a: &[u32], b: &[u32], what: &str| {
        let bad: Vec<(usize, usize)> = a.iter().zip(b).enumerate().filter(|(_, (p, q))| p != q).map(|(i, _)| (i % 1200, i / 1200)).collect();
        assert!(a.len() == b.len() && bad.is_empty(), "{what}: {} of {} pixels differ, from {:?} to {:?}", bad.len(), a.len(), bad.first(), bad.last());
    };
    let bytes = |app: &App| app.tabs[idx].frame.as_ref().map_or(0, |f| f.pixel_bytes());
    let hide = |app: &mut App| { app.release_for_background(); app.apply_trim(20); };
    app.tabs[idx].scroll = (0.0, 333.0);
    app.tabs[idx].frame = Some(page(1));
    let before = show(&mut app);
    let empty = { let f = app.tabs[idx].frame.take(); app.tabs[idx].frame = Some(crate::gui::content::Frame { canvas: Arc::new(crate::gui::content::Pixels::none()), ..f.unwrap() }); show(&mut app) };
    assert_ne!(before, empty);

    // Hidden and back, twice, before the page has painted.
    app.tabs[idx].frame = Some(page(1));
    hide(&mut app);
    assert_eq!(bytes(&app), (aw * ah * 4) as usize, "only the visible part is kept");
    same(&show(&mut app), &before, "the page as it was");
    hide(&mut app);
    same(&show(&mut app), &before, "hidden again");
    // The page has painted: its own picture shows, and that is kept next.
    let (id, epoch) = (app.tabs[idx].id, app.tabs[idx].content.as_ref().unwrap().epoch);
    app.on_content(None, id, epoch, FromContent::Frame(page(5)));
    let newer = show(&mut app);
    assert_ne!(newer, before);
    hide(&mut app);
    same(&show(&mut app), &newer, "the newer picture");

    // The window has gone before the app hears that it is hidden: Android answers with an
    // error code for its size. Then for good, and a frame painted before comes late.
    for gone in [-19i32 as u32, 0] {
        app.tabs[idx].frame = Some(page(5));
        app.tabs[idx].kept = false;
        let size = std::mem::replace(&mut app.windowless_size, winit::dpi::PhysicalSize::new(gone, gone));
        hide(&mut app);
        assert_eq!(bytes(&app), (aw * ah * 4) as usize, "the picture has the size it was shown in");
        app.windowless_size = size;
        same(&show(&mut app), &newer, "back after the window had gone");
    }

    // A level that waited until the app was on its way back takes nothing of the tab in front.
    for level in [40, 60, 80] { app.apply_trim_to(level, false); }
    same(&show(&mut app), &newer, "back after the system asked for memory");
    hide(&mut app);
    // The system asks for memory: nothing is kept.
    app.apply_trim(40);
    assert_eq!(bytes(&app), 0);
    same(&show(&mut app), &empty, "nothing kept");
    // Never in a window or at a zoom it was not painted for, nor for a page that has gone.
    let mut kept = |app: &mut App| { app.tabs[idx].frame = Some(page(1)); app.tabs[idx].kept = false; hide(app); assert!(app.tabs[idx].kept); };
    kept(&mut app);
    app.settings.show_bookmarks_bar = !app.settings.show_bookmarks_bar;
    show(&mut app);
    assert_eq!(bytes(&app), 0, "another size");
    app.settings.show_bookmarks_bar = !app.settings.show_bookmarks_bar;
    kept(&mut app);
    app.tabs[idx].zoom = 1.5;
    show(&mut app);
    assert_eq!(bytes(&app), 0, "another zoom");
    app.tabs[idx].zoom = 1.0;
    kept(&mut app);
    let epoch = app.tabs[idx].content.as_ref().unwrap().epoch;
    app.on_content(None, id, epoch, FromContent::Committed { load: 0, url: Url::parse("https://example.test/next").unwrap(), title: String::new(), push_history: true, source: Default::default(), opaque: false });
    assert!(app.tabs[idx].frame.as_ref().is_none_or(|f| f.pixel_bytes() == 0), "another page");
    // Hidden after the commit, before the new page has painted: the picture on
    // show is still the old page's and is not kept under the new address.
    let next = |app: &mut App, n: u32| {
        let epoch = app.tabs[idx].content.as_ref().unwrap().epoch;
        app.on_content(None, id, epoch, FromContent::Committed { load: 0, url: Url::parse(&format!("https://example.test/{n}")).unwrap(), title: String::new(), push_history: true, source: Default::default(), opaque: false });
    };
    app.on_content(None, id, epoch, FromContent::Frame(page(1)));
    next(&mut app, 2);
    hide(&mut app);
    assert!(!app.tabs[idx].kept && bytes(&app) == 0, "the page before");
    app.on_content(None, id, epoch, FromContent::Frame(page(2)));
    hide(&mut app);
    assert!(app.tabs[idx].kept, "the new page has painted");
    // Another renderer takes the tab over.
    app.replace_renderer(idx, None);
    assert!(!app.tabs[idx].kept && app.tabs[idx].frame.is_none(), "another renderer");
    app.tabs[idx].frame = Some(page(1));
    hide(&mut app);
    assert!(!app.tabs[idx].kept && bytes(&app) == 0, "a picture carried over to another renderer");
    app.tabs[idx].outlived = false;
    // A private window keeps none.
    app.options.private = true;
    app.tabs[idx].frame = Some(page(1));
    hide(&mut app);
    assert_eq!(bytes(&app), 0);
}

/// A tab left behind keeps the visible part of its page, packed, and shows it
/// pixel for pixel on the way back; its frame is gone meanwhile.
#[test]
fn a_tab_behind_is_packed_and_comes_back_as_it_was() {
    let _guard = lock();
    let mut app = headless_app("packed-tabs");
    let other = app.new_tab(Some("data:text/html,other"), false);
    let tabs = [1, 2, 3].map(|_| app.new_tab(Some("data:text/html,x"), false));
    let area = app.chrome().page_area();
    let (aw, ah) = (area.w as u32, area.h as u32);
    let page = |seed: u32| {
        let mut c = Canvas::new(aw, ah * 3);
        for (i, px) in c.data.iter_mut().enumerate() { *px = 0xff00_0000 | (i as u32 / aw / 3 + seed) * 7919 % 0xff_ffff; }
        frame_from(&mut c, ah as f32 * 3.0)
    };
    let show = |app: &mut App| {
        app.paint(1200, 800);
        app.canvas.data.chunks(1200).skip(area.y as usize).take(ah as usize).flatten().copied().collect::<Vec<u32>>()
    };
    let held = |app: &App, i: usize| app.tabs[i].frame.as_ref().map_or(0, |f| f.pixel_bytes());
    let mut before = Vec::new();
    for (n, &i) in tabs.iter().enumerate() {
        app.activate_tab(i);
        app.tabs[i].outlived = false;
        app.tabs[i].scroll = (0.0, 333.0);
        app.tabs[i].frame = Some(page(n as u32 * 1000));
        before.push(show(&mut app));
    }
    app.activate_tab(other);
    // Not at once: the user may be back in a moment.
    let due = app.pack_resting_tabs().expect("a time to pack");
    assert!(due > std::time::Instant::now() && tabs.iter().all(|&i| held(&app, i) > 0));
    for &i in &tabs { app.pack_tab(i); }
    assert!(tabs.iter().all(|&i| held(&app, i) == 0 && app.tabs[i].kept));
    assert!(app.packed_bytes() * 10 < (aw * ah * 4) as usize * 3, "{} bytes", app.packed_bytes());
    assert!(app.pack_resting_tabs().is_none(), "nothing left to do");
    for (n, &i) in tabs.iter().enumerate() {
        app.activate_tab(i);
        assert_eq!(app.tabs[i].scroll, (0.0, 333.0));
        assert!(show(&mut app) == before[n], "tab {n} as it was");
        assert!(app.tabs[i].packed.is_none());
        app.activate_tab(other);
        app.pack_tab(i);
    }
    // Over the limit the one used longest ago goes, and is blank until its page paints.
    let one = app.tabs[tabs[2]].packed.as_ref().unwrap().bytes();
    app.limit_packed(one);
    assert_eq!(tabs.map(|i| app.tabs[i].packed.is_some()), [false, false, true]);
    assert!(!app.tabs[tabs[0]].kept && held(&app, tabs[0]) == 0);
}

/// Out of view (the app hidden, or another tab in front) the next page does not
/// paint when it takes the place of the one on show. What the user finds on the
/// way back under its address is never a picture of the last one, whichever
/// way that one came and in whichever order.
#[test]
fn no_picture_of_the_last_page_waits_under_the_address_of_the_next() {
    use crate::gui::content::{FromContent, LayerInfo, LayerTree, Pixels, TileData, TileKey, TileLayerKind, TileUpdate, TiledFrame};
    const PAGE: u32 = 0xff12_3456;
    const BEHIND: u32 = 0xff65_4321;
    let _guard = lock();
    let frame = |tiles: bool, (w, h): (u32, u32)| {
        let mut c = Canvas::new(w, h * 2);
        c.data.fill(PAGE);
        let mut f = frame_from(&mut c, h as f32 * 2.0);
        f.background = Color::rgb(0x65, 0x43, 0x21);
        if tiles {
            f.canvas = Arc::new(Pixels::default());
            let base = LayerInfo { id: 0, kind: TileLayerKind::Base, origin_dev: (0, 0), size_dev: (w, h), offset_dev: (0, 0), opaque: true, sticky: None, props: None, backdrop: None };
            let at = (0..h.div_ceil(256)).flat_map(|row| (0..w.div_ceil(256)).map(move |col| (col, row)));
            let updates = at.map(|(col, row)| TileUpdate { key: TileKey { layer: 0, col: col as _, row: row as _ }, gen: 1, data: TileData::Solid(PAGE), patch: None }).collect();
            f.tiles = Some(TiledFrame::new(Arc::new(LayerTree { layers: vec![base], scale: 1.0, background: Color::WHITE }), updates));
        }
        f
    };
    let mut wrong = Vec::new();
    for (hidden, packed) in [(true, false), (false, false), (false, true)] {
        for tiles in [false, true] {
            for order in ["frame commit", "commit", "frame back commit", "back commit", "frame frame commit", "commit old", "first", "first commit", "frame", "none"] {
                let mut app = headless_app("last-picture");
                let other = app.new_tab(Some("data:text/html,other"), false);
                let idx = app.new_tab(Some("data:text/html,x"), false);
                app.activate_tab(idx);
                let (id, epoch) = (app.tabs[idx].id, app.tabs[idx].content.as_ref().unwrap().epoch);
                let area = app.chrome().page_area();
                let size = (area.w as u32, area.h as u32);
                let commit = |app: &mut App| app.on_content(None, id, epoch, FromContent::Committed { load: 0, url: Url::parse("https://example.test/next").unwrap(), title: String::new(), push_history: true, source: Default::default(), opaque: false });
                let shown = |app: &mut App, color: u32| {
                    app.paint(1200, 800);
                    app.canvas.data.chunks(1200).skip(area.y as usize).take(area.h as usize).flatten().filter(|p| **p == color).count()
                };
                app.on_content(None, id, epoch, FromContent::Frame(frame(tiles, size)));
                assert!(shown(&mut app, PAGE) > 100_000, "the page is on show");
                // (In view the last picture stays until the next page paints.)
                if order.starts_with("first") { commit(&mut app); }
                if hidden {
                    app.in_background = true;
                    app.release_for_background();
                    app.apply_trim(20);
                } else {
                    app.activate_tab(other);
                    if packed { app.pack_tab(idx); }
                }
                let back = |app: &mut App| if hidden { app.in_background = false } else { app.activate_tab(idx) };
                let mut away = true;
                for step in order.split(' ') {
                    match step {
                        // Painted before the page heard that it is out of view.
                        "frame" => app.on_content(None, id, epoch, FromContent::Frame(frame(tiles, size))),
                        // Of the renderer the tab had before.
                        "old" => app.on_content(None, id, epoch.wrapping_sub(1), FromContent::Frame(frame(tiles, size))),
                        "commit" => commit(&mut app),
                        "back" => { back(&mut app); away = false; }
                        _ => {}
                    }
                }
                if away { back(&mut app); }
                let (page, behind) = (shown(&mut app, PAGE), shown(&mut app, BEHIND));
                if ["frame", "none"].contains(&order) {
                    assert!(page > 100_000, "its own page is on show again: hidden {hidden} packed {packed} tiles {tiles} {order}");
                } else if page + behind > 0 { wrong.push(format!("{} {} [{order}]: {page} pixels of the page, {behind} of its background", if hidden { "hidden" } else if packed { "packed" } else { "other tab" }, if tiles { "tiles" } else { "canvas" })); }
            }
        }
    }
    assert!(wrong.is_empty(), "{} cases:\n{}", wrong.len(), wrong.join("\n"));
}

/// Events that come before the time to wake up do not put it off.
#[test]
fn a_time_to_wake_up_is_not_put_off_by_the_events_before_it() {
    let mut app = headless_app("wake-up");
    let (t, ms) = (std::time::Instant::now(), std::time::Duration::from_millis);
    assert!(!app.wake_due(t) && app.arm_wakeup(None).is_none(), "an idle window sleeps");
    assert_eq!(app.arm_wakeup(Some(t + ms(500))), Some(t + ms(500)));
    // An event, or a wait that ended just too early.
    for at in [100, 300, 499] {
        assert!(!app.wake_due(t + ms(at)));
        assert_eq!(app.arm_wakeup(Some(t + ms(at + 500))), Some(t + ms(500)));
    }
    assert!(app.wake_due(t + ms(500)) && !app.wake_due(t + ms(500)), "once");
    assert_eq!(app.arm_wakeup(Some(t + ms(1000))), Some(t + ms(1000)), "the next one");
    assert_eq!(app.arm_wakeup(Some(t + ms(600))), Some(t + ms(600)), "a nearer one");
    assert!(app.arm_wakeup(None).is_none() && !app.wake_due(t + ms(5000)), "nothing to wait for any more");
}

/// A step of the loading line on the last paint gives the pixels of a paint.
#[test]
fn a_step_of_the_loading_line_is_the_same_as_a_paint() {
    let _guard = lock();
    let mut app = headless_app("line-step");
    populate(&mut app);
    app.force_mobile = true;
    let active = app.active;
    app.tabs[active].loading = Some(Url::parse("http://localhost/").unwrap());
    app.toasts.clear();
    let (w, h) = (412, 800);
    app.line_at = Some(0.3);
    app.paint(w, h);
    app.paint(w, h);
    let first = app.canvas.data.clone();
    assert!(app.only_the_line_moves() && app.line_can_step(w, h));
    app.line_at = Some(0.6);
    let rows = app.step_line().expect("a step");
    let stepped = app.canvas.data.clone();
    app.paint(w, h);
    assert!(stepped == app.canvas.data, "the same as a paint");
    let differs = |y: usize| first[y * w as usize..(y + 1) * w as usize] != stepped[y * w as usize..(y + 1) * w as usize];
    let changed: Vec<usize> = (0..h as usize).filter(|&y| differs(y)).collect();
    assert!(!changed.is_empty() && changed.iter().all(|y| rows.contains(y)), "{changed:?} in {rows:?}");
    assert!(rows.len() <= 10, "a strip: {rows:?}");
    // Not with other pixels, another address, or something that has its own time.
    assert!(!app.line_can_step(w, h + 1));
    app.url_field.set_text("http://localhost/other");
    assert!(!app.line_can_step(w, h));
    app.paint(w, h);
    assert!(app.line_can_step(w, h));
    app.toasts.push(("a note".into(), std::time::Instant::now()));
    assert!(!app.only_the_line_moves());
}

/// A tab that loads is drawn again and again only where that shows.
#[test]
fn a_loading_tab_asks_for_redraws_only_where_it_shows() {
    let mut app = headless_app("loading-redraws");
    for _ in 0..2 {
        let id = app.next_tab_id;
        app.next_tab_id += 1;
        app.tabs.push(Tab::new(id));
    }
    app.active = app.tabs.len() - 1;
    let behind = app.active - 1;
    assert!(app.next_wakeup().is_none(), "nothing loads");
    app.tabs[behind].loading = Some(Url::parse("http://localhost/").unwrap());
    let now = std::time::Instant::now();
    assert!(app.next_wakeup().is_some_and(|at| at >= now + std::time::Duration::from_millis(100)), "it turns in the tab bar, ten steps a second");
    app.force_mobile = true;
    assert!(app.next_wakeup().is_none(), "a phone has no tab bar");
    app.active = behind;
    assert!(app.next_wakeup().is_some(), "the line under the toolbar");
    app.fullscreen = true;
    assert!(app.next_wakeup().is_none(), "there is no toolbar");
    app.force_mobile = false;
    assert!(app.next_wakeup().is_none(), "nor a tab bar");
}

#[test]
fn a_download_asks_for_a_redraw_only_when_what_shows_of_it_changes() {
    use super::downloads::DownloadItem;
    use super::loader::DownloadEvent;
    let mut app = headless_app("download-redraws");
    let id = app.next_tab_id;
    app.next_tab_id += 1;
    app.tabs.push(Tab::new(id));
    app.active = app.tabs.len() - 1;
    app.downloads.items.clear();
    app.downloads.items.push(DownloadItem::new(1, "u".into(), "a.bin".into(), "/tmp/a.bin".into(), Some(1_000_000), true, Default::default()));
    for mobile in [true, false] {
        app.force_mobile = mobile;
        app.downloads.get_mut(1).unwrap().done = 0;
        app.paint(1200, 800);
        assert!(app.next_wakeup().is_none(), "a download that stands still draws nothing");
        // 1000 messages of a thousandth each.
        let (mut asked, now) = (0, std::time::Instant::now());
        for i in 1..=1000u64 {
            app.on_download(DownloadEvent::Progress { id: 1, done: i * 1000, total: Some(1_000_000) });
            if let Some(at) = app.next_wakeup() {
                assert!(at >= now + std::time::Duration::from_millis(100), "ten a second at most");
                asked += 1;
                let before = app.canvas.data.clone();
                app.paint(1200, 800);
                assert!(app.canvas.data != before, "mobile {mobile}, message {i}: there is something new to see");
                assert!(app.next_wakeup().is_none(), "once");
            }
        }
        // (48 pieces of the ring, 100 numbers in the text.)
        let expected = if mobile { 0..=0 } else { 100..=148 };
        assert!(expected.contains(&asked), "mobile {mobile}: {asked} redraws");
    }
    // Without a size the status bar counts what has come.
    app.downloads.get_mut(1).unwrap().total = None;
    for (mobile, done) in [(true, 5_000_000), (false, 9_000_000)] {
        app.force_mobile = mobile;
        app.paint(1200, 800);
        app.on_download(DownloadEvent::Progress { id: 1, done, total: None });
        assert_eq!(app.next_wakeup().is_some(), !mobile, "mobile {mobile}");
    }
}

/// The bar goes once the page answers, also when another event comes first and
/// ends the redraws of a busy page.
#[test]
fn the_not_responding_bar_is_drawn_over_once_the_page_answers() {
    // (Tests of the dark theme change the colours of every window.)
    let _guard = lock();
    let mut app = headless_app("hang-bar");
    let id = app.next_tab_id;
    app.next_tab_id += 1;
    let mut tab = Tab::new(id);
    let (handle, _) = super::content::ContentHandle::detached(id, 1, None);
    tab.content = Some(handle);
    app.tabs.push(tab);
    app.active = app.tabs.len() - 1;
    let busy = |app: &App, since| app.tabs[app.active].content.as_ref().unwrap().set_busy(since);
    app.paint(1200, 800);
    assert!(!app.hang_bar_outdated(), "nothing was drawn");
    assert!(app.next_wakeup().is_none(), "nothing to wake up for");
    busy(&app, super::content::now_ms());
    assert!(app.next_wakeup().is_none(), "a busy page alone is not drawn again and again");
    std::thread::sleep(super::HANG_AFTER + std::time::Duration::from_millis(50));
    let without = app.canvas.data.clone();
    app.paint(1200, 800);
    assert!(app.canvas.data != without, "the bar shows");
    assert!(app.next_wakeup().is_some() && !app.hang_bar_outdated(), "it stays while the page is busy");
    let (bar, wait, stop) = app.hang_bar().unwrap();
    // The page does not hear of a finger on it.
    assert!(app.over_page_bar(bar.x + 5.0, bar.y + 5.0) && app.over_page_bar(wait.x + 5.0, wait.y + 5.0) && app.over_page_bar(stop.x + 5.0, stop.y + 5.0));
    assert!(!app.over_page_bar(bar.x + 5.0, bar.bottom() + 5.0));
    // Its shortest text is whole on a phone 320 wide.
    let room = 320.0 - (bar.right() - wait.x) - 24.0;
    let width = app.engine.fonts.measure(app.ui_font, super::chrome::UI_FONT, super::render::HANG_SHORT);
    assert!(width <= room, "{width} of {room}");
    busy(&app, 0);
    assert!(app.hang_bar_outdated(), "a redraw is due");
    assert!(!app.hang_bar_outdated(), "one is enough");
    app.paint(1200, 800);
    assert!(app.canvas.data == without, "the bar is gone");
    assert!(!app.hang_bar_outdated());
}
