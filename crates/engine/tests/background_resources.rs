//! Images, stylesheets and web fonts added after the window's load event
//! are fetched in the background (over loopback HTTP with gated responses).
//! The restyle that finds them does not wait for the network, sheets apply
//! when they arrive and fonts follow `font-display`.

use rabbithole_engine::layout::DisplayItem;
use rabbithole_engine::net::Url;
use rabbithole_engine::{gfx::Canvas, Engine, Page, Viewport};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// path → (content type, body, gated: answered only once the gate opens)
type Routes = HashMap<String, (String, Vec<u8>, bool)>;

/// Holds back the answers of gated routes until opened (so tests check
/// what happens while a request is pending without relying on timing).
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        let (open, changed) = self.0.as_ref();
        *open.lock().unwrap() = true;
        changed.notify_all();
    }

    fn wait(&self) -> bool {
        let (open, changed) = self.0.as_ref();
        let (open, _) = changed
            .wait_timeout_while(open.lock().unwrap(), Duration::from_secs(30), |open| !*open)
            .unwrap();
        *open
    }
}

/// A loopback HTTP server answering each request on its own thread.
fn serve(routes: Routes) -> (String, Gate) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let routes = Arc::new(routes);
    let gate = Gate::default();
    let held = gate.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let routes = routes.clone();
            let gate = held.clone();
            std::thread::spawn(move || {
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap().to_string();
                let (status, mime, body, gated) = match routes.get(&path) {
                    Some((m, b, g)) => (200, m.as_str(), b.as_slice(), *g),
                    None => (404, "text/plain", &b"not found"[..], false),
                };
                if gated && !gate.wait() {
                    return;
                }
                let _ = write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            });
        }
    });
    (origin, gate)
}

fn route(routes: &mut Routes, path: &str, mime: &str, body: impl Into<Vec<u8>>, gated: bool) {
    routes.insert(path.into(), (mime.into(), body.into(), gated));
}

fn open(origin: &str) -> (Engine, Page) {
    open_at_dpr(origin, 1.0)
}

fn open_at_dpr(origin: &str, dpr: f32) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.set_device_pixel_ratio(dpr);
    engine.loader.load_images = false;
    let vp = Viewport { width: 800.0, height: 600.0 };
    let url = Url::parse(&format!("{origin}/")).unwrap();
    let loaded = engine.loader.load(&url.to_string(), vp).expect("page loads");
    let page = engine.build_page(loaded, vp);
    (engine, page)
}

/// Run the page's tasks until `done` holds.
fn run_until(engine: &Engine, page: &mut Page, done: impl Fn(&Page) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(page) {
        assert!(Instant::now() < deadline, "timed out waiting for page resources");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

fn painted(page: &Page, needle: &str) -> bool {
    page.display_list.items.iter().any(|i| matches!(i, DisplayItem::Text { text, .. } if text.contains(needle)))
}

#[test]
fn fetch_body_and_its_clone_read_before_the_server_finishes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let tail = Gate::default();
    let server_tail = tail.clone();
    let server = std::thread::spawn(move || {
        let mut socket = loop {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let is_fragmented = {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                let is_fragmented = line.split_whitespace().nth(1) == Some("/fragmented");
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                is_fragmented
            };
            if is_fragmented {
                break socket;
            }
            // The page can request its favicon while the Fetch is starting.
            socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        };
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 11\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nfirst").unwrap();
        assert!(server_tail.wait());
        socket.write_all(b"second").unwrap();
    });

    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let mut page = engine.load_html("<!doctype html><p>Fetch control</p>", Url::parse(&origin).unwrap(), Viewport { width: 640.0, height: 480.0 });
    eval(&engine, &mut page, r#"
        var firstChunks = '', fullBodies = '', fetchFailure = '';
        async function prefix(reader) {
            const decoder = new TextDecoder();
            let first = '';
            while (first.length < 5) {
                const { done, value } = await reader.read();
                if (done) throw new Error('Body ended before first fragment');
                first += decoder.decode(value);
            }
            return first;
        }
        async function rest(reader) {
            const decoder = new TextDecoder();
            let last = '';
            for (;;) {
                const { done, value } = await reader.read();
                if (done) return last;
                last += decoder.decode(value);
            }
        }
        (async () => {
            const original = await fetch('/fragmented');
            const copy = original.clone();
            const left = original.body.getReader(), right = copy.body.getReader();
            const [a, b] = await Promise.all([prefix(left), prefix(right)]);
            firstChunks = a + '|' + b;
            const [endA, endB] = await Promise.all([rest(left), rest(right)]);
            fullBodies = (a + endA) + '|' + (b + endB);
        })().catch(error => fetchFailure = String(error));
    "#);
    let mut wait = |condition| {
        let end = Instant::now() + Duration::from_secs(8);
        while eval(&engine, &mut page, condition) != "true" {
            assert!(Instant::now() < end, "Fetch condition {condition} did not settle: {}", eval(&engine, &mut page, "fetchFailure"));
            engine.tick(&mut page);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait("firstChunks === 'first|first' && fullBodies === ''");
    tail.open();
    wait("fullBodies === 'firstsecond|firstsecond'");
    server.join().unwrap();
}

#[test]
fn idle_same_origin_frame_paints_images_and_dispatches_events() {
    let mut routes = Routes::new();
    route(&mut routes, "/warm.png", "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    route(&mut routes, "/late.png", "image/png", include_bytes!("fixtures/images/blue_40x20.png").to_vec(), true);
    route(&mut routes, "/broken.png", "image/png", "invalid PNG", true);
    let (origin, gate) = serve(routes);
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        r#"<!doctype html><body style="margin:0">
        <img src="/warm.png" style="position:absolute;left:120px">
        <iframe id="frame" style="display:block;border:0;width:100px;height:60px" srcdoc="
          <body style='margin:0'><script>
          var events = [];
          function addCachedImage() {
              const image = document.createElement('img');
              image.style.display = 'block';
              image.onload = () => events.push('warm:load');
              image.onerror = () => events.push('warm:error');
              image.src = '/warm.png';
              document.body.appendChild(image);
          }
          </script>"></iframe>
        <script>
        function addImage(name) {
            const doc = f.document;
            const image = doc.createElement('img');
            image.style.display = 'block';
            image.setAttribute('onload', `events.push('${name}:load')`);
            image.setAttribute('onerror', `events.push('${name}:error')`);
            image.setAttribute('src', '/' + name + '.png');
            doc.body.appendChild(image);
        }
        </script>"#,
        Url::parse(&origin).unwrap(),
        Viewport { width: 160.0, height: 80.0 },
    );
    run_until(&engine, &mut page, |p| !p.frames_loading() && p.next_script_due().is_none());
    let in_flight = |p: &Page| p.frames.children[0].page.as_ref().unwrap().images_in_flight();
    let pixel = |p: &Page, x: usize, y: usize| {
        let mut canvas = Canvas::new(160, 80);
        engine.render(p, &mut canvas, 0.0, 0.0);
        canvas.data[y * 160 + x]
    };

    // The top-level document has primed the cache. A new image in the
    // idle frame must still receive its load event.
    assert_eq!(pixel(&page, 125, 5), 0xff0000);
    eval(&engine, &mut page, "var f = document.getElementById('frame').contentWindow; f.addCachedImage(); ''");
    assert_eq!(in_flight(&page), 0);
    run_until(&engine, &mut page, |p| p.next_script_due().is_none());
    assert_eq!(eval(&engine, &mut page, "f.events.join()"), "warm:load");
    assert_eq!(pixel(&page, 5, 5), 0xff0000);

    // The parent can also create images directly in the child document.
    eval(&engine, &mut page, "addImage('late'); addImage('broken'); ''");
    std::thread::sleep(Duration::from_millis(30));
    engine.tick(&mut page);
    assert_eq!(in_flight(&page), 2);
    assert_eq!(pixel(&page, 5, 15), 0xffffff);
    gate.open();
    // No frame timer, input or geometry change will force a tick. The
    // outstanding images must be enough to schedule their own delivery.
    run_until(&engine, &mut page, |p| p.next_script_due().is_none());
    assert_eq!(in_flight(&page), 0);
    assert_eq!(pixel(&page, 5, 15), 0x0000ff);
    engine.tick(&mut page);
    assert_eq!(eval(&engine, &mut page, "Array.from(f.events).sort().join()"), "broken:error,late:load,warm:load");
}

#[test]
fn empty_css_imports_do_not_request_the_document() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html>
        <style>@import url(); @import url(''); @import url(""); @import ""; @import url(real.css);</style>
        <div>box</div>"#, false);
    route(&mut routes, "/real.css", "text/css", "div { width: 123px }", false);
    let (origin, _) = serve(routes);
    let mut engine = Engine::new_bundled_fonts_only();
    let vp = Viewport { width: 800.0, height: 600.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), vp).unwrap();
    // Check actual fetches before the page drains its resource timing queue.
    let requests: Vec<_> = loaded.resource_timings.lock().unwrap().iter()
        .filter(|e| e.dest == rabbithole_engine::net::Destination::Style)
        .map(|e| e.request_url.to_string())
        .collect();
    assert_eq!(requests, [format!("{origin}/real.css")]);
    let mut page = engine.build_page(loaded, vp);
    assert_eq!(eval(&engine, &mut page, "String(document.querySelector('div').offsetWidth)"), "123");
}

#[test]
fn nested_css_images_follow_the_elements_color_scheme() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", "<!doctype html><div></div>", false);
    let (origin, _) = serve(routes);
    let (engine, mut page) = open(&origin);
    let a = "light-dark(url(light-a.png), url(dark-a.png))";
    let b = "light-dark(url(light-b.png), url(dark-b.png))";
    for image in [
        format!("image-set({a} 1x)"),
        format!("-webkit-cross-fade({a}, {b}, 25%)"),
        format!("image-set(-webkit-cross-fade({a}, {b}, 25%) 1x)"),
    ] {
        let specified = eval(&engine, &mut page, &format!(
            "var box = document.querySelector('div'); box.style.backgroundImage = ''; box.style.backgroundImage = '{image}'; box.style.backgroundImage"
        ));
        assert!(specified.contains("light-a.png") && specified.contains("dark-a.png"), "{image}: {specified}");
        for (scheme, other) in [("dark", "light"), ("light", "dark")] {
            let computed = eval(&engine, &mut page, &format!(
                "box.style.colorScheme = '{scheme}'; getComputedStyle(box).backgroundImage"
            ));
            assert!(computed.contains(&format!("{scheme}-a.png")) && !computed.contains(other), "{image}: {computed}");
            if image.contains("cross-fade") {
                assert!(computed.contains(&format!("{scheme}-b.png")), "{image}: {computed}");
            }
        }
    }
    let specified = eval(&engine, &mut page,
        "box.style.backgroundImage = 'none'; box.style.backgroundImage = 'image-set(light-dark(url(a.png), image-set(url(b.png) 1x)) 1x)'; box.style.backgroundImage"
    );
    assert_eq!(specified, "none", "an indirect image-set() must not replace the previous value");
}

#[test]
fn nested_css_fade_fetches_only_selected_images_and_paints_their_blend() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><body style="margin:0">
        <div style="width:40px;height:20px;color-scheme:dark;
            background-image:image-set(-webkit-cross-fade(
                light-dark(url(light-a.png), url(red.png)),
                light-dark(url(light-b.png), url(blue.png)), 25%) 1x)"></div>"#, false);
    route(&mut routes, "/red.png", "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    route(&mut routes, "/blue.png", "image/png", include_bytes!("fixtures/images/blue_40x20.png").to_vec(), false);
    let (origin, _) = serve(routes);
    let mut engine = Engine::new_bundled_fonts_only();
    let vp = Viewport { width: 80.0, height: 40.0 };
    let loaded = engine.loader.load(&format!("{origin}/"), vp).unwrap();
    let mut images: Vec<_> = loaded.resource_timings.lock().unwrap().iter()
        .map(|e| e.request_url.to_string())
        .filter(|url| url.ends_with(".png"))
        .collect();
    images.sort();
    assert_eq!(images, [format!("{origin}/blue.png"), format!("{origin}/red.png")]);
    let page = engine.build_page(loaded, vp);
    let mut canvas = Canvas::new(80, 40);
    engine.render(&page, &mut canvas, 0.0, 0.0);
    assert_eq!(canvas.data[5 * 80 + 5], 0xbf0040); // 75% red, 25% blue
}

fn css_image_page(origin: &str, html: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(html, Url::parse(origin).unwrap(), Viewport { width: 320.0, height: 240.0 });
    (engine, page)
}

#[test]
fn replacing_and_removing_a_background_unpins_its_pixels() {
    let mut routes = Routes::new();
    for i in 0..8 {
        route(&mut routes, &format!("/{i}.png"), "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    }
    let (origin, _) = serve(routes);
    let (engine, mut page) = css_image_page(&origin, "<!doctype html><div style='width:32px;height:20px'></div>");
    let node = page.doc.find_element("div").unwrap();
    for i in 0..8 {
        page.doc.set_attr(node, "style", Some(&format!("width:32px;height:20px;background-image:url({i}.png)")));
        engine.restyle(&mut page);
        run_until(&engine, &mut page, |p| p.images_in_flight() == 0);
        assert!(page.background_images.contains_key(&format!("{origin}/{i}.png")));
        assert_eq!(page.background_images.len(), 1);
    }
    engine.loader.trim_image_cache(true);
    assert_eq!(engine.loader.image_cache_stats().0, 1, "only the visible image should still be held");
    eval(&engine, &mut page, "document.querySelector('div').remove()");
    engine.restyle(&mut page);
    assert!(page.background_images.is_empty());
    engine.loader.trim_image_cache(true);
    assert_eq!(engine.loader.image_cache_stats(), (0, 0, 0, 0));
}

#[test]
fn forgetting_the_canvas_releases_the_old_display_list_and_repaints_every_pixel() {
    let mut routes = Routes::new();
    route(&mut routes, "/red.png", "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    let (origin, _) = serve(routes);
    let (engine, mut page) = css_image_page(&origin,
        "<!doctype html><body style='margin:0'><div style='height:20px;background:url(red.png)'></div>");
    let old = Arc::downgrade(&page.background_images[&format!("{origin}/red.png")].rgba);
    let mut canvas = Canvas::new(320, 240);
    engine.render_damage(&mut page, &mut canvas);
    assert_eq!(canvas.data[0], 0xff0000);

    eval(&engine, &mut page, "document.querySelector('div').style.background = 'blue'");
    assert!(page.background_images.is_empty());
    engine.loader.trim_image_cache(true);
    assert!(old.upgrade().is_some(), "the previous paint is still needed for damage");
    page.incr.forget_canvas();
    engine.loader.trim_image_cache(true);
    assert!(old.upgrade().is_none());
    assert!(engine.paint_damage_since(&mut page, (0.0, 0.0)).is_none());

    canvas.data.fill(0x123456);
    let damage = engine.render_damage(&mut page, &mut canvas);
    assert_eq!(damage, [rabbithole_engine::gfx::Rect::new(0.0, 0.0, 320.0, 240.0)]);
    assert_eq!(canvas.data[0], 0x0000ff);
    let mut fresh = Canvas::new(320, 240);
    engine.render(&page, &mut fresh, 0.0, 0.0);
    assert!(canvas.data == fresh.data);
    assert!(engine.render_damage(&mut page, &mut canvas).is_empty());
}

/// The name a mask image is kept under: it is not the request a background of
/// the same URL makes.
fn mask_key(origin: &str, name: &str) -> String {
    format!("{}{origin}/{name}.png", rabbithole_layout::MASK_IMAGE_KEY_PREFIX)
}

#[test]
fn restyles_preserve_other_css_image_users_and_hover_can_reuse_the_cache() {
    let mut routes = Routes::new();
    for name in ["shared", "before", "after", "marker", "border", "mask", "far"] {
        route(&mut routes, &format!("/{name}.png"), "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    }
    route(&mut routes, "/hover.png", "image/png", include_bytes!("fixtures/images/blue_40x20.png").to_vec(), false);
    route(&mut routes, "/shape.svg", "image/svg+xml", r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#, false);
    let (origin, _) = serve(routes);
    let (engine, mut page) = css_image_page(&origin, r#"<!doctype html>
        <style>
          body { margin: 0 }
          #target, #other { width: 40px; height: 20px; background-image: url(shared.png) }
          #target:hover { background-image: url(hover.png) }
          #other { background-image: url(shared.png), url(shape.svg) }
          #other::before { content: url(before.png) }
          #other::after { content: ""; display: block; background-image: url(after.png) }
          li { list-style-image: url(marker.png); border-image-source: url(border.png); mask-image: url(mask.png) }
          aside { position: absolute; top: 8000px; background-image: url(far.png) }
        </style>
        <div id="target"></div><div id="other"></div><ul><li>item</li></ul><aside>far</aside>"#);
    let target = page.doc.find_element("div").unwrap();
    let pixel = |p: &Page| {
        let mut canvas = Canvas::new(320, 240);
        engine.render(p, &mut canvas, 0.0, 0.0);
        canvas.data[5 * 320 + 5]
    };
    assert_eq!(pixel(&page), 0xff0000);
    engine.set_hover(&mut page, Some(target));
    run_until(&engine, &mut page, |p| p.images_in_flight() == 0);
    assert_eq!(pixel(&page), 0x0000ff);
    for name in ["shared", "before", "after", "marker", "border", "far"] {
        assert!(page.background_images.contains_key(&format!("{origin}/{name}.png")), "{name}");
    }
    assert!(page.background_images.contains_key(&mask_key(&origin, "mask")));
    assert!(page.background_images.contains_key(&format!("{origin}/shape.svg")));
    let key = format!("{origin}/hover.png");
    let old = Arc::downgrade(&page.background_images[&key]);
    engine.set_hover(&mut page, None);
    assert!(!page.background_images.contains_key(&key));
    assert_eq!(pixel(&page), 0xff0000);
    engine.set_hover(&mut page, Some(target));
    assert!(Arc::ptr_eq(&page.background_images[&key], &old.upgrade().unwrap()));
    assert_eq!(pixel(&page), 0x0000ff);
    eval(&engine, &mut page, "const t = document.querySelector('#target'); t.style.backgroundImage = 'none'; getComputedStyle(t).backgroundImage; t.style.backgroundImage = ''; getComputedStyle(t).backgroundImage");
    assert!(page.background_images.contains_key(&key));
    assert_eq!(pixel(&page), 0x0000ff, "synchronous style reads must not lose a restored image");
    assert_eq!(eval(&engine, &mut page, "document.elementFromPoint(5,5).id"), "target");
    engine.check_incremental(&mut page).unwrap();
}

#[test]
fn inactive_mask_keyframes_survive_a_background_change() {
    let mut routes = Routes::new();
    for name in ["first", "last"] {
        route(&mut routes, &format!("/{name}.png"), "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), false);
    }
    let (origin, _) = serve(routes);
    let (engine, mut page) = css_image_page(&origin, r#"<!doctype html>
        <div style="width:40px;height:20px;mask-image:url(first.png);background-image:url(last.png)"></div>"#);
    let last = mask_key(&origin, "last");
    eval(&engine, &mut page, r#"
        const t = document.querySelector('div');
        const a = t.animate([{maskImage:'url(first.png)'}, {maskImage:'url(last.png)'}], {duration:1000,fill:'both'});
        a.pause(); a.currentTime = 1000; getComputedStyle(t).maskImage;
    "#);
    run_until(&engine, &mut page, |p| p.background_images.contains_key(&last) && p.images_in_flight() == 0);
    let loaded = Arc::downgrade(&page.background_images[&last]);
    eval(&engine, &mut page, "a.currentTime = 0");
    engine.tick(&mut page);
    assert!(eval(&engine, &mut page, "getComputedStyle(t).maskImage").contains("first.png"));
    eval(&engine, &mut page, "t.style.backgroundImage = 'none'");
    engine.restyle(&mut page);
    engine.loader.trim_image_cache(true);
    assert!(Arc::ptr_eq(&page.background_images[&last], &loaded.upgrade().unwrap()));
    assert!(eval(&engine, &mut page, "a.currentTime = 1000; getComputedStyle(t).maskImage").contains("last.png"));
}

#[test]
fn a_late_background_reply_cannot_repin_a_replaced_image() {
    let mut routes = Routes::new();
    for name in ["obsolete", "active", "shared"] {
        route(&mut routes, &format!("/{name}.png"), "image/png", include_bytes!("fixtures/images/red_20x10.png").to_vec(), true);
    }
    let (origin, gate) = serve(routes);
    let (engine, mut page) = css_image_page(&origin, "<!doctype html><div style='height:20px'></div>");
    let node = page.doc.find_element("div").unwrap();
    for value in ["url(obsolete.png),url(active.png)", "none", "url(active.png),url(shared.png)"] {
        if value.contains("shared") {
            eval(&engine, &mut page, "document.body.insertAdjacentHTML('beforeend', '<img src=shared.png>')");
        }
        page.doc.set_attr(node, "style", Some(&format!("height:20px;background-image:{value}")));
        engine.restyle(&mut page);
        assert!(page.images_in_flight() > 0);
    }
    gate.open();
    run_until(&engine, &mut page, |p| p.images_in_flight() == 0);
    assert_eq!(page.background_images.len(), 2);
    assert!(page.background_images.contains_key(&format!("{origin}/active.png")));
    assert!(page.background_images.contains_key(&format!("{origin}/shared.png")));
    assert_eq!(eval(&engine, &mut page, "String(document.images[0].naturalWidth)"), "20");
}

#[test]
fn script_inserted_stylesheet_loads_in_the_background() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><body><div id="t" style="height:10px">box</div></body>"#, false);
    route(&mut routes, "/late.css", "text/css", "@import url(more.css); #t { width: 123px }", true);
    route(&mut routes, "/more.css", "text/css", "#t { min-height: 45px }", false);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    // The server holds the sheet back while the insertion and layout finish.
    eval(
        &engine,
        &mut page,
        "window.loaded = 0; const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'late.css'; l.onload = () => window.loaded++; document.head.appendChild(l); document.getElementById('t').offsetWidth; ''",
    );
    engine.relayout_only(&mut page);
    assert!(page.resources_in_flight());
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetWidth)"), "784");
    gate.open();
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetWidth)"), "123");
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('t').offsetHeight)"), "45", "imported sheet applies");
    assert_eq!(eval(&engine, &mut page, "String(window.loaded)"), "1", "load event");
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
}

/// A page whose script adds `@font-face { font-family: 'Late Font' }` with
/// `display`; the font is held back until the gate opens.
fn font_page(display: &str) -> (Engine, Page, Gate) {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><body><p><span id="p" style="font: 20px 'Late Font', sans-serif">Hello wide world</span></p><p>Other text</p><div id="ch" style="font: 20px 'Late Font'; width: 10ch">x</div></body>"#, false);
    route(&mut routes, "/late.ttf", "font/ttf", include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec(), true);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    eval(
        &engine,
        &mut page,
        &format!("const s = document.createElement('style'); s.textContent = \"@font-face {{ font-family: 'Late Font'; src: url(late.ttf); font-display: {display} }}\"; document.head.appendChild(s); ''"),
    );
    engine.relayout_only(&mut page);
    (engine, page, gate)
}

fn text_width(engine: &Engine, page: &mut Page) -> String {
    eval(engine, page, "String(document.getElementById('p').getBoundingClientRect().width)")
}

#[test]
fn block_font_hides_its_text_until_it_arrives() {
    // (Returns although the font is held back: nothing waited for it.)
    let (engine, mut page, gate) = font_page("block");
    assert!(page.resources_in_flight());
    // Block period: laid out with the fallback, painted invisible; other
    // text shows.
    assert!(!painted(&page, "Hello"), "text in its block period is invisible");
    assert!(painted(&page, "Other"));
    let fallback = text_width(&engine, &mut page);
    let ch = eval(&engine, &mut page, "String(document.getElementById('ch').offsetWidth)");
    let before = page.incr.stats.clone();
    gate.open();
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    assert!(painted(&page, "Hello"), "text shows once its font arrived");
    // Only the text naming the family is restyled and laid out again.
    assert_eq!(page.incr.stats.style_full, before.style_full, "no full restyle when the font arrives");
    assert_eq!(page.incr.stats.layout_full, before.layout_full, "no full layout when the font arrives");
    assert_ne!(text_width(&engine, &mut page), fallback, "the web font replaced the fallback");
    assert_ne!(eval(&engine, &mut page, "String(document.getElementById('ch').offsetWidth)"), ch, "`ch` follows the web font");
    if let Err(e) = engine.check_incremental(&mut page) {
        panic!("{e}");
    }
}

#[test]
fn swap_font_shows_the_fallback_then_swaps() {
    let (engine, mut page, gate) = font_page("swap");
    assert!(page.resources_in_flight());
    assert!(painted(&page, "Hello"), "swap: no block period");
    let fallback = text_width(&engine, &mut page);
    gate.open();
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    assert_ne!(text_width(&engine, &mut page), fallback);
}

#[test]
fn optional_font_arriving_late_is_not_used() {
    let (engine, mut page, gate) = font_page("optional");
    assert!(page.resources_in_flight());
    let fallback = text_width(&engine, &mut page);
    // The short block (and swap) period ends: the fallback shows.
    run_until(&engine, &mut page, |p| painted(p, "Hello"));
    // Only then does the font arrive.
    gate.open();
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    assert_eq!(text_width(&engine, &mut page), fallback, "no swap after the swap period");
}

/// Before the window `load` event, fonts and sheets the page asks for load
/// at once (they delay `load`): scripts measuring during loading (as
/// tests do) see them applied.
#[test]
fn resources_requested_during_loading_apply_before_load() {
    let mut routes = Routes::new();
    route(
        &mut routes,
        "/",
        "text/html",
        r#"<!doctype html><style>@font-face { font-family: 'Late Font'; src: url(late.ttf) }</style><body><script>
           const s = document.createElement('span'); s.id = 'p'; s.style.font = '20px sans-serif'; s.textContent = 'Hello wide world';
           document.body.appendChild(s);
           window.fallback = s.getBoundingClientRect().width;
           s.style.fontFamily = "'Late Font', sans-serif";
           window.early = s.getBoundingClientRect().width;
           const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'late.css'; document.head.appendChild(l);
           window.addEventListener('load', () => { window.atLoad = getComputedStyle(document.body).marginLeft; });
         </script></body>"#,
        false,
    );
    route(&mut routes, "/late.ttf", "font/ttf", include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec(), false);
    route(&mut routes, "/late.css", "text/css", "body { margin-left: 33px }", false);
    let (origin, _gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    let early = eval(&engine, &mut page, "String(window.early)");
    assert_ne!(early, eval(&engine, &mut page, "String(window.fallback)"));
    assert_eq!(early, text_width(&engine, &mut page), "measured with the web font");
    assert_eq!(eval(&engine, &mut page, "window.atLoad"), "33px", "the sheet applied before load");
}

/// A body made of many small parts, all already received, is read in a few
/// turns of the page's event loop, not one turn per part: a turn can take a
/// long time on a busy page, and segment-by-segment media players read their
/// responses part by part.
#[test]
fn buffered_fetch_body_parts_are_read_within_a_few_turns() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    const PARTS: usize = 40;
    let server = std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut socket, _)) = listener.accept() else { return };
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let target = {
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                target
            };
            if target != "/parts" {
                let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n").unwrap();
            for _ in 0..PARTS {
                socket.write_all(b"4\r\nabcd\r\n").unwrap();
                socket.flush().unwrap();
                std::thread::sleep(Duration::from_millis(3));
            }
            socket.write_all(b"0\r\n\r\n").unwrap();
            return;
        }
    });
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    let mut page = engine.load_html("<!doctype html><p>Fetch control</p>", Url::parse(&origin).unwrap(), Viewport { width: 640.0, height: 480.0 });
    eval(&engine, &mut page, r#"
        var reads = 0, total = 0, finished = false, failure = '', got = false;
        (async () => {
            const response = await fetch('/parts');
            got = true;
            await new Promise(r => setTimeout(r, 600));
            const reader = response.body.getReader();
            for (;;) {
                const { done, value } = await reader.read();
                if (done) break;
                reads++;
                total += value.byteLength;
            }
            finished = true;
        })().catch(e => failure = String(e));
    "#);
    let end = Instant::now() + Duration::from_secs(10);
    while eval(&engine, &mut page, "got") != "true" {
        assert!(Instant::now() < end, "no response: {}", eval(&engine, &mut page, "failure"));
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(2));
    }
    // Let every part arrive and the page start reading.
    let settle = Instant::now() + Duration::from_millis(700);
    while Instant::now() < settle {
        engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut turns = 0;
    while eval(&engine, &mut page, "finished") != "true" {
        assert!(Instant::now() < end, "body not read: {} reads {}", eval(&engine, &mut page, "failure"), eval(&engine, &mut page, "reads"));
        engine.tick(&mut page);
        turns += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(eval(&engine, &mut page, "total"), (PARTS * 4).to_string());
    let reads: usize = eval(&engine, &mut page, "reads").parse().unwrap();
    assert!(reads > 10, "the body should arrive in many parts, got {reads}");
    assert!(turns < reads / 2, "{reads} parts took {turns} turns");
    server.join().unwrap();
}

#[test]
fn clearing_resource_timings_keeps_pending_requests_and_observer_records() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html>
        <script src="/parser.js"></script>
        <script>
            const early = [], live = [], late = [];
            const paths = entries => entries.map(e => new URL(e.name).pathname);
            function observe(target) {
                const observer = new PerformanceObserver(list => target.push(...paths(list.getEntries())));
                observer.observe({type: 'resource', buffered: true});
            }
            observe(early);
            const current = new PerformanceObserver(list => live.push(...paths(list.getEntries())));
            current.observe({type: 'resource'});
            const pending = document.createElement('script');
            pending.src = '/pending.js';
            document.head.appendChild(pending);
            performance.clearResourceTimings();
            performance.setResourceTimingBufferSize(1);
            observe(late);
            window.entries = () => paths(performance.getEntriesByType('resource')).join();
        </script>"#, false);
    route(&mut routes, "/parser.js", "text/javascript", "void 0", false);
    route(&mut routes, "/pending.js", "text/javascript", "void 0", true);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    // The parser script has finished. The other script started before
    // clearResourceTimings, but cannot finish until the gate opens.
    let _ = engine.tick(&mut page);
    let cleared = eval(&engine, &mut page, "entries()");
    gate.open();
    assert_eq!(cleared, "");
    let deadline = Instant::now() + Duration::from_secs(5);
    while eval(&engine, &mut page, "late.length") == "0" {
        assert!(Instant::now() < deadline, "the pending script did not reach its observer");
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(eval(&engine, &mut page, "entries()"), "/pending.js");
    assert_eq!(eval(&engine, &mut page, "early.join()"), "/parser.js,/pending.js");
    assert_eq!(eval(&engine, &mut page, "live.join()"), "/pending.js");
    assert_eq!(eval(&engine, &mut page, "late.join()"), "/pending.js");
}

#[test]
fn resource_timing_keeps_the_render_blocking_status_at_request_time() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html><head>
        <script src="/classic.js"></script>
        <script defer src="/defer.js"></script>
        <script type="module" src="/module.js"></script>
        <script id="early" async blocking="other render" src="/explicit.js"></script>
        <script>document.getElementById('early').removeAttribute('blocking')</script>
        <link rel="stylesheet" href="/head.css">
        <link rel="stylesheet" media="print" href="/print.css">
        <link rel="stylesheet" media="(min-resolution: 2dppx)" href="/dense.css">
        <link rel="stylesheet" media="(max-resolution: 2dppx)" href="/sparse.css">
        <link rel="alternate stylesheet" title="other" href="/alt.css">
        </head><body>
        <script src="/body.js"></script>
        <link rel="stylesheet" blocking="render" href="/body.css">"#, false);
    let expected = [
        ("classic.js", true), ("defer.js", false), ("module.js", false), ("explicit.js", true),
        ("body.js", false), ("head.css", true), ("print.css", false), ("alt.css", false),
        ("dense.css", true), ("sparse.css", false), ("dense-import.css", true),
        ("body.css", false), ("import.css", true), ("other.css", false), ("late.css", false),
        ("late-blocking.css", true), ("late.js", false), ("late-blocking.js", true),
    ];
    for (name, _) in expected {
        let mime = if name.ends_with(".js") { "text/javascript" } else { "text/css" };
        let body = match name {
            "head.css" => "@import url(import.css); @import url(other.css) print;",
            "dense.css" => "@import url(dense-import.css) (min-resolution: 2dppx);",
            _ => " ",
        };
        route(&mut routes, &format!("/{name}"), mime, body, false);
    }
    let (origin, _) = serve(routes);
    let (engine, mut page) = open_at_dpr(&origin, 2.625);
    eval(&engine, &mut page, r#"
        for (const blocking of [false, true]) {
            const script = document.createElement('script'), link = document.createElement('link');
            const name = blocking ? '/late-blocking' : '/late';
            script.src = name + '.js';
            link.rel = 'stylesheet';
            link.href = name + '.css';
            if (blocking) {
                script.setAttribute('blocking', 'render');
                link.setAttribute('blocking', 'render');
            }
            document.head.appendChild(script);
            document.head.appendChild(link);
            script.removeAttribute('blocking');
        }
    "#);
    let deadline = Instant::now() + Duration::from_secs(10);
    let actual = loop {
        let _ = engine.tick(&mut page);
        let actual = eval(&engine, &mut page, r#"performance.getEntriesByType('resource').map(e =>
            new URL(e.name).pathname.slice(1) + '=' + e.renderBlockingStatus).join(' ')"#);
        if actual.split_whitespace().count() >= expected.len() || Instant::now() >= deadline {
            break actual;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    for (name, blocking) in expected {
        let status = if blocking { "blocking" } else { "non-blocking" };
        let entry = format!("{name}={status}");
        assert!(actual.split_whitespace().any(|e| e == entry), "missing {entry}, got {actual}");
    }
}

#[test]
fn first_contentful_paint_includes_an_image_replaced_by_a_stylesheet() {
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", r#"<!doctype html>
        <style>img { content: url(/image.svg) }</style><img><script>void 0</script>"#, false);
    route(&mut routes, "/image.svg", "image/svg+xml",
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><circle cx="16" cy="16" r="15"/></svg>"#, false);
    let (origin, _) = serve(routes);
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load(&format!("{origin}/"), Viewport { width: 800.0, height: 600.0 }).unwrap();
    let content = eval(&engine, &mut page, "getComputedStyle(document.querySelector('img')).content");
    assert_eq!(content, format!("url(\"{origin}/image.svg\")"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while eval(&engine, &mut page, "performance.getEntriesByName('first-contentful-paint').length") != "1" {
        assert!(Instant::now() < deadline, "the rendered CSS image produced no paint timing");
        let _ = engine.tick(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What a frame that does nothing else loads late arrives in it, and then neither the frame nor
/// the page above it asks to be run again. (The time to look for the answer was always ten
/// milliseconds ahead: the frame ran only when something else was due in it, and if the load ended
/// after that, never again. The page was woken for it for ever.)
fn late_load_in_a_frame(frame: &str, add: &str, gated: bool, shows: &str) {
    let mut routes = Routes::new();
    let inner = "<!doctype html><p id=p style=margin:0><span id=s>Hello wide world</span></p>";
    route(&mut routes, "/", "text/html", format!("<!doctype html><body><p>top</p>{frame}</body>"), false);
    route(&mut routes, "/in", "text/html", inner, false);
    route(&mut routes, "/outer", "text/html", "<!doctype html><iframe id=f src=/in></iframe>", false);
    route(&mut routes, "/late.css", "text/css", "#p { width: 77px }", gated);
    route(&mut routes, "/late.ttf", "font/ttf", include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec(), gated);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    let rests = |p: &Page| p.next_script_due().is_none();
    run_until(&engine, &mut page, |p| p.document_load_complete() && rests(p));
    fn innermost(p: &Page) -> &Page {
        p.frames.children.first().and_then(|c| c.page.as_deref()).map_or(p, innermost)
    }
    let state = format!("(() => {{ let w = window; while (w.document.getElementById('f')) w = w.document.getElementById('f').contentWindow; const d = w.document; return {shows} }})()");
    let before = eval(&engine, &mut page, &state);
    let _ = eval(&engine, &mut page, &format!("{{ let w = window; while (w.document.getElementById('f')) w = w.document.getElementById('f').contentWindow; const d = w.document; {} }} 1", add.replace("ORIGIN", &origin)));
    let _ = eval(&engine, &mut page, &state);
    let _ = engine.tick(&mut page);
    assert!(!gated || innermost(&page).resources_in_flight(), "the load was not seen");
    // While it waits, one look in ten milliseconds, no more.
    if gated {
        // The frame's time comes: it does not move away with the clock.
        std::thread::sleep(Duration::from_millis(30));
        let due = innermost(&page).next_script_due().expect("the frame has a load in flight");
        let now = engine.start.elapsed().as_secs_f64() * 1000.0;
        assert!(due <= now, "the frame is still due in {} ms", due - now);
        let polls = std::cell::Cell::new(0);
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(300) {
            let due = page.next_script_due().expect("a load is in flight");
            let now = engine.start.elapsed().as_secs_f64() * 1000.0;
            if due > now { std::thread::sleep(Duration::from_secs_f64((due - now) / 1000.0)); }
            let _ = engine.tick(&mut page);
            polls.set(polls.get() + 1);
        }
        assert!(polls.get() <= 40, "{} runs of the page in 300 ms", polls.get());
        gate.open();
    }
    run_until(&engine, &mut page, |p| !innermost(p).resources_in_flight());
    run_until(&engine, &mut page, rests);
    let after = eval(&engine, &mut page, &state);
    assert_eq!(after != before, gated, "the frame showed {before}, then {after}");
}

const SHEET: &str = "const l = d.createElement('link'); l.rel = 'stylesheet'; l.href = 'ORIGIN/late.css'; d.head.appendChild(l)";
const FONT: &str = "const s = d.createElement('style'); s.textContent = \"@font-face { font-family: 'Late Font'; src: url(ORIGIN/late.ttf) } #s { font: 20px 'Late Font', sans-serif }\"; d.head.appendChild(s)";
const WIDTH: &str = "w.getComputedStyle(d.getElementById('p')).width";
const FACE: &str = "[...d.fonts].map(f => f.status).join()";

#[test]
fn a_late_stylesheet_arrives_in_an_idle_frame() {
    late_load_in_a_frame("<iframe id=f src=/in></iframe>", SHEET, true, WIDTH);
}

#[test]
fn a_late_font_arrives_in_an_idle_frame() {
    late_load_in_a_frame("<iframe id=f src=/in></iframe>", FONT, true, FACE);
}

#[test]
fn a_late_font_arrives_in_a_frame_of_a_frame() {
    late_load_in_a_frame("<iframe id=f src=/outer></iframe>", FONT, true, FACE);
}

#[test]
fn a_late_stylesheet_arrives_in_a_hidden_frame() {
    late_load_in_a_frame("<div style='visibility:hidden;height:0;overflow:hidden'><iframe id=f src=/in></iframe></div>", SHEET, true, WIDTH);
}

#[test]
fn a_late_stylesheet_that_fails_lets_the_page_rest() {
    late_load_in_a_frame("<iframe id=f src=/in></iframe>", &SHEET.replace("late.css", "missing.css"), false, WIDTH);
}

/// Icon sheets break their `data:` pictures into lines indented with tabs.
#[test]
fn data_pictures_with_tabs_or_other_letters_are_drawn() {
    let svg = |extra: &str| format!("data:image/svg+xml,<svg width=\"20\" height=\"20\" \\\n\t\txmlns=\"http://www.w3.org/2000/svg\">\\\n\t<title>{extra}</title><path fill=\"rgb(0,0,255)\" d=\"M0 0h20v20H0z\"/></svg>");
    let html = format!("<!doctype html><style>body {{ margin: 0; display: flex }} p {{ margin: 0; width: 20px; height: 20px }} #a::before {{ content: url('{}'); display: block }} #b {{ background: url('{}') }}</style><p id=a></p><p id=b></p>", svg("a"), svg("menú"));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, Url::parse_absolute("http://example.test/").unwrap(), Viewport { width: 60.0, height: 30.0 });
    engine.settle_for_snapshot(&mut page, Duration::from_millis(100));
    let frame = engine.snapshot(&page);
    for x in [10, 30] {
        let i = (10 * frame.width + x) as usize * 4;
        assert_eq!(frame.rgba[i..i + 3], [0, 0, 255], "x {x}");
    }
}

/// `faces` (the `@font-face` rules; `late.ttf` is held back) and `body`,
/// with every other resource here; then a script adds `added`.
fn faces_page(faces: &str, body: &str, added: &str) -> (Engine, Page, Gate) {
    let font = || include_bytes!("../../../assets/fonts/DejaVuSerif-Bold.ttf").to_vec();
    let mut routes = Routes::new();
    route(&mut routes, "/", "text/html", format!("<!doctype html><style>{faces} p {{ font-size: 20px }}</style><body>{body}</body>"), false);
    route(&mut routes, "/here.ttf", "font/ttf", font(), false);
    route(&mut routes, "/late.ttf", "font/ttf", font(), true);
    let (origin, gate) = serve(routes);
    let (engine, mut page) = open(&origin);
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    eval(&engine, &mut page, &format!("const s = document.createElement('style'); s.textContent = `{added}`; document.head.append(s); ''"));
    engine.relayout_only(&mut page);
    (engine, page, gate)
}

/// Of `words`, those painted.
fn shown<'a>(page: &Page, words: &[&'a str]) -> Vec<&'a str> {
    words.iter().copied().filter(|w| painted(page, w)).collect()
}

/// The late font comes: everything shows and nothing was left stale.
fn all_shown_at_the_end(engine: &Engine, page: &mut Page, gate: &Gate, words: &[&str]) {
    gate.open();
    run_until(engine, page, |p| !p.resources_in_flight());
    assert_eq!(shown(page, words), words);
    if let Err(e) = engine.check_incremental(page) {
        panic!("{e}");
    }
}

#[test]
fn a_late_weight_or_style_hides_only_its_own_text() {
    let words = ["Plain", "Heavy", "Slanted", "Medium"];
    let (engine, mut page, gate) = faces_page(
        "@font-face { font-family: Fam; src: url(here.ttf) } @font-face { font-family: Fam; font-style: italic; src: url(here.ttf) }",
        "<p style='font-family: Fam'>Plain</p><p style='font-family: Fam; font-weight: 700'>Heavy</p><p style='font-family: \"Fam\"; font-style: italic'>Slanted</p><p style='font-family: Fam; font-weight: 500'>Medium</p>",
        "@font-face { font-family: Fam; font-weight: 700; src: url(late.ttf) }",
    );
    assert!(page.resources_in_flight());
    assert_eq!(shown(&page, &words), ["Plain", "Slanted", "Medium"], "only the bold text waits for the bold face");
    all_shown_at_the_end(&engine, &mut page, &gate, &words);
}

#[test]
fn a_late_unicode_range_subset_hides_only_its_characters() {
    let words = ["Latin", "Кириллица", "mixed"];
    let (engine, mut page, gate) = faces_page(
        "@font-face { font-family: Fam; src: url(here.ttf); unicode-range: U+0-FF }",
        "<p style='font-family: Fam'>Latin</p><p style='font-family: Fam'>Кириллица</p><p style='font-family: Fam'>mixed буквы here</p>",
        "@font-face { font-family: Fam; src: url(late.ttf); unicode-range: U+400-4FF }",
    );
    assert!(page.resources_in_flight());
    assert_eq!(shown(&page, &words), ["Latin", "mixed"]);
    // Of the mixed line, what stands before and after the Cyrillic word.
    let items = &page.display_list.items;
    let clips: Vec<_> = items.windows(2)
        .filter_map(|w| match w {
            [DisplayItem::PushClip(r), DisplayItem::Text { text, x, .. }] if text.contains("mixed") => Some((r.x < *x, r.right())),
            _ => None,
        })
        .collect();
    assert_eq!(clips.len(), 2, "two parts of the line are painted");
    assert!(clips[0].0 && !clips[1].0 && clips[0].1 < clips[1].1);
    all_shown_at_the_end(&engine, &mut page, &gate, &words);
    assert!(!page.display_list.items.iter().any(|i| matches!(i, DisplayItem::PushClip(_))));
}

#[test]
fn a_late_family_hides_neither_its_neighbours_nor_the_lists_after_it() {
    let words = ["First", "Second", "Backup", "Behind"];
    let (engine, mut page, gate) = faces_page(
        "@font-face { font-family: Here; src: url(here.ttf) }",
        "<p><span style='font-family: Here'>First</span> <span style='font-family: Late'>Second</span></p><p style='font-family: Here, Late'>Backup</p><p style='font-family: Nowhere, Late'>Behind</p>",
        "@font-face { font-family: Late; src: url(late.ttf) }",
    );
    assert!(page.resources_in_flight());
    // (A family that does not exist is passed over: the late one is the first.)
    assert_eq!(shown(&page, &words), ["First", "Backup"]);
    all_shown_at_the_end(&engine, &mut page, &gate, &words);
}

#[test]
fn a_face_that_fails_hides_nothing() {
    let words = ["Plain", "Heavy"];
    let (engine, mut page, _gate) = faces_page(
        "@font-face { font-family: Fam; src: url(here.ttf) }",
        "<p style='font-family: Fam'>Plain</p><p style='font-family: Fam; font-weight: 700'>Heavy</p>",
        "@font-face { font-family: Fam; font-weight: 700; src: url(missing.ttf) }",
    );
    assert!(painted(&page, "Plain"));
    run_until(&engine, &mut page, |p| !p.resources_in_flight());
    assert_eq!(shown(&page, &words), words);
}

#[test]
fn each_face_follows_its_own_font_display() {
    let words = ["Plain", "Heavy", "Slanted"];
    let (engine, mut page, gate) = faces_page(
        "@font-face { font-family: Fam; src: url(here.ttf) }",
        "<p style='font-family: Fam'>Plain</p><p style='font-family: Fam; font-weight: 700'>Heavy</p><p style='font-family: Fam; font-style: italic'>Slanted</p>",
        "@font-face { font-family: Fam; font-weight: 700; src: url(late.ttf); font-display: swap } @font-face { font-family: Fam; font-style: italic; src: url(late.ttf?2); font-display: block }",
    );
    assert!(page.resources_in_flight());
    assert_eq!(shown(&page, &words), ["Plain", "Heavy"]);
    all_shown_at_the_end(&engine, &mut page, &gate, &words);
}

/// Another sheet declares the same face, from another address: the text
/// goes on with the font it has until the new one is here.
#[test]
fn a_face_declared_again_hides_nothing() {
    let words = ["Plain", "Heavy"];
    let (engine, mut page, gate) = faces_page(
        "@font-face { font-family: Fam; src: url(here.ttf) } @font-face { font-family: Fam; font-weight: 700; src: url(here.ttf) }",
        "<p style='font-family: Fam'>Plain</p><p style='font-family: Fam; font-weight: 700'>Heavy</p>",
        "@font-face { font-family: Fam; src: url(late.ttf) } @font-face { font-family: Fam; font-weight: 700; src: url(late.ttf) }",
    );
    assert!(page.resources_in_flight());
    assert_eq!(shown(&page, &words), words);
    all_shown_at_the_end(&engine, &mut page, &gate, &words);
}
