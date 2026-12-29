//! Image loading after the first layout: script-set `src`, lazy loading,
//! srcset density choice, broken images, video posters.

use rabbithole_engine::dom::{Document, NodeId};
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

const VP: Viewport = Viewport { width: 800.0, height: 600.0 };

fn base() -> Url {
    let dir = format!("{}/tests/fixtures/images/", env!("CARGO_MANIFEST_DIR"));
    Url::parse(&format!("file://{dir}page.html")).unwrap()
}

fn by_id(page: &Page, id: &str) -> NodeId {
    page.doc.descendants(Document::ROOT).find(|&n| page.doc.attr(n, "id") == Some(id)).unwrap()
}

/// Tick until background image loads have landed.
fn settle(engine: &Engine, page: &mut Page) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let _ = engine.tick(page);
        if page.images_in_flight() == 0 || std::time::Instant::now() > deadline {
            let _ = engine.tick(page);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn script_set_src_loads_and_fires_load() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<body><img id=i alt="x"><script>
        var i = document.getElementById('i');
        i.onload = function () { document.title = 'loaded ' + i.naturalWidth + 'x' + i.naturalHeight + ' ' + i.complete; };
        i.src = 'red_20x10.png';
        var pre = new Image();
        pre.onload = function () { document.body.setAttribute('data-pre', pre.naturalWidth); };
        pre.src = 'blue_40x20.png';
    </script></body>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let i = by_id(&page, "i");
    let img = page.images.get(&i).expect("dynamic src loaded");
    assert_eq!((img.width, img.height), (20, 10));
    assert_eq!(page.title, "loaded 20x10 true");
    let body = page.doc.body().unwrap();
    assert_eq!(page.doc.attr(body, "data-pre"), Some("40"));
    assert_eq!(page.rect_of(i).map(|r| (r.w, r.h)), Some((20.0, 10.0)));
}

#[test]
fn window_load_follows_eager_image_load_without_prefetch() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.prefetch_images = false;
    let html = r#"<img id=image src="red_20x10.png"><script>
        const order = [];
        document.getElementById('image').onload = () => order.push('image');
        window.onload = () => { document.title = order.join(',') + ',window'; };
        </script>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    assert_eq!(page.title, "image,window");
}

#[test]
fn closed_dialog_image_button_loads_before_its_first_activation() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<dialog id=panel><form method=dialog><input id=button type=image src="red_20x10.png">
        </form></dialog><script>
        const panel = document.getElementById('panel');
        const button = document.getElementById('button');
        button.onload = () => document.title = String(panel.open);
        </script>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let button = by_id(&page, "button");
    assert_eq!(page.title, "false");
    assert!(page.images.get(&button).is_some_and(|image| !image.broken));
    engine.eval_in_page(&mut page, "panel.showModal()");
    let rect = page.layout_rect_of(button).expect("image button in open dialog");
    assert_eq!((rect.w, rect.h), (20.0, 10.0));
    assert_eq!(page.node_at_viewport(rect.x + 7.0, rect.y + 3.0), Some(button));
    engine.click_at(&mut page, rect.x + 7.0, rect.y + 3.0, Default::default());
    assert_eq!(engine.eval_in_page(&mut page, "JSON.stringify([panel.open, panel.returnValue])"), "'[false,\"7,3\"]'");
}

#[test]
fn lazy_images_load_when_scrolled_near() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<body style="margin:0"><div style="height:5000px"></div>
        <img id=l loading=lazy src="red_20x10.png" width=20 height=10></body>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let l = by_id(&page, "l");
    assert!(!page.images.contains_key(&l), "far lazy image must not load");
    // The box keeps its attribute size while waiting (no layout shift).
    assert_eq!(page.rect_of(l).map(|r| (r.w, r.h)), Some((20.0, 10.0)));
    engine.set_page_scroll(&mut page, 0.0, 4000.0);
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&l), "lazy image loads near the viewport");
}

/// A bar that sticks far below its place in the page: opened there (an
/// anchor), its pictures were never near before.
#[test]
fn images_of_a_stuck_bar_load_where_it_sticks() {
    let mut engine = engine_without_prefetch();
    let html = r#"<body style="margin:0"><div style="height:8000px"></div><div style="height:12000px"><div style="position:sticky;top:0">
        <img id=eager src="red_20x10.png" width=20 height=10><img id=lazy loading=lazy src="blue_40x20.png" width=20 height=10></div></div><div style="height:9000px"></div></body>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let (eager, lazy) = (by_id(&page, "eager"), by_id(&page, "lazy"));
    // Past the end of what it sticks to it is far again.
    for (y, near) in [(0.0, false), (27_000.0, false), (14_000.0, true)] {
        engine.set_page_scroll(&mut page, 0.0, y);
        settle(&engine, &mut page);
        assert_eq!((page.images.contains_key(&eager), page.images.contains_key(&lazy)), (near, near), "scrolled to {y}");
    }
}

/// A strip of pictures the user scrolls sideways: those far along it load
/// when they come near, whoever moves it and however it is placed.
#[test]
fn images_along_a_strip_load_when_it_scrolls_to_them() {
    let strip = |kind: &str, style: &str, inner: &str| {
        let imgs: String = (0..12).map(|i| format!("<img id=i{i} {kind} src='red_20x10.png?{i}' style='flex:none;width:400px;height:300px'>")).collect();
        format!("<body style='margin:0'><div id=wrap style='{style}'><div id=strip style='display:flex;overflow:auto;{inner}'>{imgs}</div></div><div style='height:9000px'></div></body>")
    };
    for (kind, style, inner, sign) in [
        ("loading=lazy", "", "width:400px", 1.0),
        ("", "", "width:400px", 1.0),
        ("loading=lazy", "", "width:400px;scroll-snap-type:x mandatory", 1.0),
        ("loading=lazy", "overflow:clip;width:400px", "width:400px", 1.0),
        ("loading=lazy", "transform:translateX(30px) scale(.5)", "width:400px", 1.0),
        ("loading=lazy", "", "width:400px;direction:rtl", -1.0),
        ("loading=lazy", "", "width:400px;height:300px;flex-direction:column", 0.0),
    ] {
        let mut engine = engine_without_prefetch();
        let mut page = engine.load_html(&strip(kind, style, inner), base(), VP);
        settle(&engine, &mut page);
        let what = format!("{kind} {style} {inner}");
        let (first, last, s) = (by_id(&page, "i0"), by_id(&page, "i11"), by_id(&page, "strip"));
        assert!(page.images.contains_key(&first) && !page.images.contains_key(&last), "{what}: before");
        // Slide by slide, as a finger or an animation does.
        for step in 1..=11 * 4 {
            let at = step as f32 * if sign == 0.0 { 75.0 } else { 100.0 };
            if sign == 0.0 { engine.set_element_scroll(&mut page, s, 0.0, at); } else { engine.set_element_scroll(&mut page, s, sign * at, 0.0); }
        }
        settle(&engine, &mut page);
        for i in 0..12 {
            assert!(page.images.contains_key(&by_id(&page, &format!("i{i}"))), "{what}: picture {i}");
        }
    }
}

/// The steps between two looks are shorter than the margin ahead: thumbnails
/// passed one at a time are there before they are seen.
#[test]
fn narrow_images_of_a_strip_are_there_before_they_are_seen() {
    let imgs: String = (0..60).map(|i| format!("<img id=i{i} loading=lazy src='red_20x10.png?{i}' style='flex:none;width:90px;height:90px;scroll-snap-align:start'>")).collect();
    let mut engine = engine_without_prefetch();
    let mut page = engine.load_html(&format!("<body style='margin:0'><div id=strip style='display:flex;overflow:auto;width:320px;scroll-snap-type:x mandatory'>{imgs}</div></body>"), base(), VP);
    settle(&engine, &mut page);
    let strip = by_id(&page, "strip");
    let ids: Vec<NodeId> = (0..60).map(|i| by_id(&page, &format!("i{i}"))).collect();
    assert!(!page.images.contains_key(&ids[59]), "the last ones wait");
    for first in 0..=56 {
        engine.set_element_scroll(&mut page, strip, first as f32 * 90.0, 0.0);
        // Before anything that this step asked for can have come.
        let missing: Vec<usize> = (first..first + 4).filter(|&i| !page.images.contains_key(&ids[i])).collect();
        assert!(missing.is_empty(), "at {first}: {missing:?}");
        settle(&engine, &mut page);
    }
}

/// Strips that a transform moves: the pictures and the backgrounds along them
/// load as they come near, while it runs.
#[test]
fn images_along_a_strip_load_when_a_transform_moves_it() {
    let slides: String = (0..12).map(|i| format!("<img id=i{i} loading=lazy src='red_20x10.png?{i}' style='flex:none;width:400px;height:300px'>")).collect();
    let backs: String = (0..12).map(|i| format!("<div style='flex:none;width:400px;height:100px;background:url(blue_40x20.png?{i})'></div>")).collect();
    let html = format!("<style>body {{ margin: 0 }} .s {{ overflow: hidden; width: 400px }} .t {{ display: flex; width: max-content }}
        @keyframes away {{ to {{ transform: translateX(-4400px) }} }} @keyframes blink {{ to {{ opacity: 0 }} }}</style>
        <div class=s><div class=t>{slides}</div></div><div class=s><div class=t>{backs}</div></div>");
    let all = |js: &str| format!("document.querySelectorAll('.t').forEach(t => {{ {js} }}); 0");
    for (js, moves) in [
        ("t.style.transform = 'translateX(-4400px)'", false),
        ("t.style.transition = 'transform 2s linear'; t.style.transform = 'translate3d(-4400px, 0, 0)'", true),
        ("t.style.animation = 'away 2s linear forwards'", true),
        ("t.animate([{ transform: 'translateX(0)' }, { transform: 'translateX(-4400px)' }], { duration: 2000, fill: 'forwards' })", true),
        ("t.style.animation = 'blink 2s linear forwards'", false),
    ] {
        let mut engine = engine_without_prefetch();
        let mut page = engine.load_html(&html, base(), VP);
        settle(&engine, &mut page);
        let ids: Vec<NodeId> = (0..12).map(|i| by_id(&page, &format!("i{i}"))).collect();
        let loaded = |page: &Page| (ids.iter().filter(|n| page.images.contains_key(n)).count(), page.background_images.len());
        let before = loaded(&page);
        assert!(before.0 < 8 && before.1 < 8 && !page.images.contains_key(&ids[11]), "{js}: {before:?}");
        engine.eval_in_page(&mut page, &all(js));
        // Two seconds and a half, in frames of 50 ms.
        for _ in 0..50 {
            engine.start -= std::time::Duration::from_millis(50);
            let _ = engine.tick(&mut page);
            let _ = engine.update_rendering(&mut page);
        }
        settle(&engine, &mut page);
        if js.contains("blink") {
            assert_eq!(loaded(&page), before, "{js}: nothing moved");
        } else {
            assert!(page.images.contains_key(&ids[11]), "{js}: the last picture");
            assert!(page.background_images.keys().any(|k| k.contains("?11")), "{js}: the last background");
        }
        if moves {
            assert_eq!(loaded(&page), (12, 12), "{js}");
        }
    }
}

/// Backgrounds along a strip that scrolls.
#[test]
fn backgrounds_along_a_strip_load_when_it_scrolls_to_them() {
    let backs: String = (0..12).map(|i| format!("<div style='flex:none;width:400px;height:100px;background:url(blue_40x20.png?{i})'></div>")).collect();
    let mut engine = engine_without_prefetch();
    let mut page = engine.load_html(&format!("<body style='margin:0'><div id=strip style='display:flex;overflow:auto;width:400px'>{backs}</div></body>"), base(), VP);
    settle(&engine, &mut page);
    assert!(page.background_images.len() < 8);
    let strip = by_id(&page, "strip");
    for step in 1..=44 {
        engine.set_element_scroll(&mut page, strip, step as f32 * 100.0, 0.0);
    }
    settle(&engine, &mut page);
    assert_eq!(page.background_images.len(), 12);
}

/// The scroller is in a shadow tree and the pictures are slotted into it; the
/// strip has no size until later.
#[test]
fn slotted_images_along_a_strip_load_when_it_scrolls_to_them() {
    let imgs: String = (0..12).map(|i| format!("<img id=i{i} loading=lazy src='red_20x10.png?{i}' style='flex:none;width:400px;height:300px'>")).collect();
    let mut engine = engine_without_prefetch();
    let mut page = engine.load_html(&format!("<body style='margin:0'><div id=host style='display:none'>{imgs}</div><script>
        host.attachShadow({{mode:'open'}}).innerHTML = '<div style=\"display:flex;overflow:auto;width:400px\"><slot></slot></div>';
        const strip = host.shadowRoot.firstChild;</script></body>"), base(), VP);
    settle(&engine, &mut page);
    let last = by_id(&page, "i11");
    assert!(!page.images.contains_key(&by_id(&page, "i0")));
    engine.eval_in_page(&mut page, "host.style.display = 'block'; 0");
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&by_id(&page, "i0")) && !page.images.contains_key(&last));
    engine.eval_in_page(&mut page, "strip.scrollLeft = 4400; 0");
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&last));
}

#[test]
fn srcset_density_follows_device_pixel_ratio() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.set_device_pixel_ratio(2.0);
    let html = r#"<img id=i srcset="red_20x10.png 1x, blue_40x20.png 2x">"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let i = by_id(&page, "i");
    let img = page.images.get(&i).unwrap();
    // 2x candidate: 40×20 pixels shown at 20×10 CSS px.
    assert_eq!((img.width, img.natural_width), (40, 20));
    assert_eq!(page.rect_of(i).map(|r| (r.w, r.h)), Some((20.0, 10.0)));
}

#[test]
fn canvas_uses_svg_coordinates_for_the_whole_image_and_source_rectangles() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.set_device_pixel_ratio(2.0);
    // Below 512 px the decoder keeps a sharper 2x raster. Above 2048 px
    // it keeps a smaller one. Neither size is visible to drawImage.
    for (width, height) in [(96, 48), (480, 480), (512, 96), (3072, 96)] {
        let html = r#"<body><script>
            let im = new Image();
            im.src = 'data:image/svg+xml;base64,' + btoa(
              '<svg xmlns="http://www.w3.org/2000/svg" width="WIDTH" height="HEIGHT" viewBox="0 0 2 2" preserveAspectRatio="none">' +
              '<path fill="red" d="M0 0H1V1H0Z"/><path fill="lime" d="M1 0H2V1H1Z"/>' +
              '<path fill="blue" d="M0 1H1V2H0Z"/><path fill="black" d="M1 1H2V2H1Z"/></svg>');
        </script></body>"#.replace("WIDTH", &width.to_string()).replace("HEIGHT", &height.to_string());
        let mut page = engine.load_html(&html, base(), VP);
        settle(&engine, &mut page);
        let got = engine.eval_in_page(&mut page, r#"(() => {
            const w = im.naturalWidth, h = im.naturalHeight;
            const c = document.createElement('canvas');
            c.width = 2*w; c.height = h;
            const ctx = c.getContext('2d');
            ctx.imageSmoothingEnabled = false;
            function sample(x,y) {
                const b = ctx.getImageData(x*w, y*h, 1, 1).data;
                return !b[3] ? '_' : b[0] > 160 ? 'R' : b[1] > 160 ? 'G' : b[2] > 160 ? 'B' : 'K';
            }
            function read() {
                const row = y => [.25,.75,1.25,1.75].map(x => sample(x,y)).join('');
                const out = row(.25) + row(.75);
                ctx.clearRect(0,0,c.width,c.height);
                return out;
            }
            let a = [w,h];
            ctx.drawImage(im,0,0); a.push(read());
            ctx.drawImage(im,0,0,w,h); a.push(read());
            ctx.drawImage(im,w/2,0,w/2,h,0,0,w,h); a.push(read());
            ctx.drawImage(im,w/2,0,w,h,0,0,2*w,h); a.push(read());
            ctx.drawImage(im,-w/2,0,w,h,0,0,2*w,h); a.push(read());
            const p = ctx.createPattern(im,'no-repeat');
            ctx.fillStyle = p;
            ctx.fillRect(0,0,2*w,h); a.push(read());
            p.setTransform({a:2,d:1});
            ctx.fillStyle = p;
            ctx.fillRect(0,0,2*w,h); a.push(read());
            return a.join(' ');
        })()"#);
        assert_eq!(got, format!("'{width} {height} RG__BK__ RG__BK__ GG__KK__ GG__KK__ __RR__BB RG__BK__ RRGGBBKK'"));
    }
}

#[test]
fn canvas_defaults_to_the_density_corrected_size_but_crops_raster_pixels() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.set_device_pixel_ratio(2.0);
    // (blue_40x20.png as a data: URL: a canvas may not read a file: image.)
    let html = r#"<img id=i style="width:7px" srcset="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACgAAAAUCAIAAABwJOjsAAAAI0lEQVR4nGNgYPg/QGjU4lGLRy0etXjU4lGLRy0etXjEWAwAQ+AdDhn7GVoAAAAASUVORK5CYII= 2x">"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let got = engine.eval_in_page(&mut page, r#"(() => {
        const c = document.createElement('canvas'), g = c.getContext('2d');
        const i = document.getElementById('i');
        g.drawImage(i,0,0);
        const a = (x,y) => g.getImageData(x,y,1,1).data[3];
        const out = [i.naturalWidth, i.naturalHeight, a(19,9), a(20,9), a(19,10)];
        g.drawImage(i,20,10,20,10,0,20,20,10);
        out.push(a(10,25));
        return out.join(' ');
    })()"#);
    assert_eq!(got, "'20 10 255 0 0 255'");
}

#[test]
fn width_descriptors_and_resize_reselect() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<img id=i style="width:100%" srcset="red_20x10.png 20w, blue_40x20.png 40w" sizes="(max-width: 500px) 20px, 40px">"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let i = by_id(&page, "i");
    assert_eq!(page.images.get(&i).unwrap().width, 40);
    engine.relayout(&mut page, Viewport { width: 400.0, height: 600.0 });
    settle(&engine, &mut page);
    assert_eq!(page.images.get(&i).unwrap().width, 20);
}

#[test]
fn broken_image_keeps_size_and_shows_alt() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<img id=a src="nope.png" alt="Alt text" width=120 height=40><img id=b src="nope2.png" alt="Inline">"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let a = by_id(&page, "a");
    assert!(page.images.get(&a).map(|i| i.broken).unwrap_or(false));
    assert_eq!(page.rect_of(a).map(|r| (r.w, r.h)), Some((120.0, 40.0)));
    use rabbithole_engine::layout::DisplayItem as D;
    let texts: Vec<&str> = page.display_list.items.iter().filter_map(|it| if let D::Text { text, .. } = it { Some(text.as_str()) } else { None }).collect();
    assert!(texts.contains(&"Alt text"), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("Inline")), "{texts:?}");
}

#[test]
fn aspect_ratio_from_attributes_before_load() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let html = r#"<div style="width:300px"><img id=i src="x.png" width=400 height=200 style="width:100%;height:auto" alt=""></div>"#;
    let page = engine.load_html(html, base(), VP);
    let i = by_id(&page, "i");
    assert_eq!(page.rect_of(i).map(|r| (r.w, r.h)), Some((300.0, 150.0)));
}

#[test]
fn animated_gif_advances_on_tick() {
    use image::codecs::gif::{GifEncoder, Repeat};
    let path = std::env::temp_dir().join(format!("rh-anim-{}.gif", std::process::id()));
    {
        let mut bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut bytes);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for c in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
                let mut b = image::RgbaImage::new(8, 8);
                for p in b.pixels_mut() {
                    *p = image::Rgba(c);
                }
                enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(60, 1))).unwrap();
            }
        }
        std::fs::write(&path, bytes).unwrap();
    }
    let mut engine = Engine::new_bundled_fonts_only();
    let html = format!(r#"<img id=g src="file://{}">"#, path.display());
    let mut page = engine.load_html(&html, base(), VP);
    let g = by_id(&page, "g");
    let img = page.images.get(&g).cloned().expect("gif loaded");
    assert!(img.is_animated());
    let _ = engine.tick(&mut page);
    assert!(page.next_script_due().is_some(), "animation schedules the next tick");
    let first = img.current_frame();
    let t0 = std::time::Instant::now();
    let mut repaint = false;
    while img.current_frame() == first && t0.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        repaint |= engine.tick(&mut page).relayout;
    }
    assert_ne!(img.current_frame(), first);
    assert!(repaint, "frame change asks for a repaint");
    let _ = std::fs::remove_file(&path);
}

/// A frame change of an animated picture damages the picture's box and
/// nothing else, and repainting that box equals a fresh paint.
#[test]
fn animated_gif_frame_change_damages_only_its_box() {
    use image::codecs::gif::{GifEncoder, Repeat};
    let path = std::env::temp_dir().join(format!("rh-anim-damage-{}.gif", std::process::id()));
    {
        let mut bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut bytes);
            enc.set_repeat(Repeat::Infinite).unwrap();
            for c in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
                let mut b = image::RgbaImage::new(40, 30);
                for p in b.pixels_mut() {
                    *p = image::Rgba(c);
                }
                enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(40, 1))).unwrap();
            }
        }
        std::fs::write(&path, bytes).unwrap();
    }
    let mut engine = Engine::new_bundled_fonts_only();
    let html = format!(r#"<body style="margin:0"><p style="margin:0;height:200px">text</p><img id=g width=40 height=30 style="display:block;margin-left:100px" src="file://{}"><p style="margin:0">more text below</p>"#, path.display());
    let mut page = engine.load_html(&html, base(), VP);
    let g = by_id(&page, "g");
    let img = page.images.get(&g).cloned().expect("gif loaded");
    let _ = engine.tick(&mut page);
    let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
    let first = engine.render_damage(&mut page, &mut canvas);
    assert_eq!(first.len(), 1, "the first paint is whole");
    assert!(engine.paint_damage_since(&mut page, (0.0, 0.0)).is_some_and(|d| d.is_empty()), "nothing changed yet");
    let before = img.current_frame();
    let t0 = std::time::Instant::now();
    while img.current_frame() == before && t0.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = engine.tick(&mut page);
    }
    assert_ne!(img.current_frame(), before);
    let damage = engine.paint_damage_since(&mut page, (0.0, 0.0)).expect("the damage is known");
    assert!(!damage.is_empty(), "the new frame must be repainted");
    let area: f32 = damage.iter().map(|r| r.w * r.h).sum();
    assert!(area <= 50.0 * 40.0, "damage {damage:?} is more than the picture's box");
    let bx = rabbithole_engine::gfx::Rect::new(100.0, 200.0, 40.0, 30.0);
    assert!(damage.iter().all(|r| r.x >= bx.x - 3.0 && r.y >= bx.y - 3.0 && r.right() <= bx.right() + 3.0 && r.bottom() <= bx.bottom() + 3.0), "{damage:?}");
    let repainted = engine.render_damage(&mut page, &mut canvas);
    assert!(repainted.iter().map(|r| r.w * r.h).sum::<f32>() <= 50.0 * 40.0);
    let mut fresh = rabbithole_engine::gfx::Canvas::new(800, 600);
    engine.render(&mut page, &mut fresh, 0.0, 0.0);
    assert!(canvas.data == fresh.data, "the damage repaint differs from a fresh paint");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn video_poster_and_picture_type() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<video id=v poster="blue_40x20.png" controls></video>
        <picture><source type="image/jxl" srcset="nope.jxl"><source type="image/png" srcset="blue_40x20.png"><img id=p src="red_20x10.png"></picture>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let v = by_id(&page, "v");
    assert_eq!(page.images.get(&v).map(|i| i.width), Some(40));
    assert_eq!(page.rect_of(v).map(|r| (r.w, r.h)), Some((40.0, 20.0)));
    let p = by_id(&page, "p");
    assert_eq!(page.images.get(&p).map(|i| i.width), Some(40));
}

/// A video without controls, poster or frame represents nothing: no black
/// box over what is behind it (page fallback images show through).
#[test]
fn video_without_poster_or_controls_is_transparent() {
    use rabbithole_engine::layout::DisplayItem;
    let mut engine = Engine::new_bundled_fonts_only();
    let html = r#"<body style="margin:0"><video id=v width=200 height=100 muted playsinline></video><video id=c controls width=200 height=100></video>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    let rect_of = |id: &str| page.rect_of(by_id(&page, id)).unwrap();
    let (v, c) = (rect_of("v"), rect_of("c"));
    let dark_inside = |r: &rabbithole_engine::gfx::Rect| {
        page.display_list.items.iter().any(|it| matches!(it, DisplayItem::Rect { rect, color, .. } if color.r < 64 && color.g < 64 && color.b < 64 && color.a > 0 && rect.x >= r.x - 0.5 && rect.y >= r.y - 0.5 && rect.x + rect.w <= r.x + r.w + 0.5 && rect.y + rect.h <= r.y + r.h + 0.5))
    };
    assert!(!dark_inside(&v), "posterless video without controls painted a dark box");
    assert!(dark_inside(&c), "video with controls keeps its player surface");
}

mod image_preload {
    use super::*;
    use rabbithole_engine::net::{
        orb, BrokeredResponse, BrokeredSocket, Destination, FetchError, NetworkBroker,
        RedirectCheck, Request, Response, ResponseType,
    };
    use std::sync::{mpsc, Arc, Condvar, Mutex};
    use std::time::Duration;

    const PNG: &[u8] = include_bytes!("fixtures/images/red_20x10.png");
    const OWNER: &str = "https://owner.test/page";

    #[derive(Default)]
    struct Broker {
        requests: Mutex<Vec<(String, Destination, Option<Url>, rabbithole_engine::net::Initiator)>>,
        blocked: Mutex<Vec<String>>,
        gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
        burst: Option<(mpsc::Sender<()>, Mutex<bool>, Condvar)>,
    }

    impl NetworkBroker for Broker {
        fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
            if req.url.path == "/favicon.ico" {
                return Err(FetchError::Http(404));
            }
            let initiator = req.referer.as_ref();
            self.requests.lock().unwrap().push((req.url.to_string(), req.dest, initiator.cloned(), req.client().clone()));
            if let Some((started, open, signal)) = &self.burst {
                started.send(()).unwrap();
                let (_guard, wait) = signal.wait_timeout_while(open.lock().unwrap(), Duration::from_secs(10), |open| !*open).unwrap();
                assert!(!wait.timed_out(), "image requests must leave the page free to release them");
            }
            if req.url.path == "/hold.png" {
                if let Some((started, release)) = self.gate.lock().unwrap().take() {
                    started.send(()).unwrap();
                    release.recv_timeout(Duration::from_secs(10)).unwrap();
                }
            }

            // Exercise the real ORB decision before returning any bytes. Even
            // a decodable body must not rescue a rejected response header.
            let mime = if req.url.path == "/refused" { "application/json" } else { "image/png" };
            let headers = vec![("content-type".into(), mime.into()), ("x-content-type-options".into(), "nosniff".into())];
            let url_list = vec![req.url.clone()];
            let meta = orb::Meta { mode: req.mode, dest: req.dest, client: req.client(), url_list: &url_list, status: 200, headers: &headers };
            let bytes = if req.url.path == "/bad" { &b"bad image"[..] } else { PNG };
            let body = match orb::gate(&meta, Box::new(std::io::Cursor::new(bytes)), false) {
                Ok(passed) => passed.body,
                Err(orb::GateError::Blocked(_)) => {
                    self.blocked.lock().unwrap().push(req.url.path.clone());
                    return Err(FetchError::Other("blocked by ORB".into()));
                }
                Err(orb::GateError::Read(e)) => return Err(FetchError::Io(e.to_string())),
            };
            Ok(BrokeredResponse {
                peer: None,
                url: req.url.clone(), status: 200, reason: None, headers,
                content_length: None, kind: ResponseType::Basic, url_list,
                opaque: false, raw_head: None, abort: None, body,
            })
        }

        fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
            panic!("unexpected socket")
        }
    }

    #[test]
    fn repeated_image_updates_share_a_limit_and_drain_every_request() {
        let (started, requests) = mpsc::channel();
        let broker = Arc::new(Broker {
            burst: Some((started, Mutex::new(false), Condvar::new())),
            ..Broker::default()
        });
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader.fetcher.network_broker = Some(broker.clone());
        let owner = Url::parse_absolute(OWNER).unwrap();
        let mut page = engine.load_html(r#"<!doctype html><body><script>
            var loaded = 0, images = [];
            function add(i) {
                const img = new Image();
                img.onload = () => ++loaded;
                img.src = '/burst/' + i + '.png';
                images.push(img);
            }
        </script>"#, owner.clone(), VP);
        settle(&engine, &mut page);

        // Separate syncs used to start independent workers without a shared limit.
        for i in 0..18 {
            engine.eval_in_page(&mut page, &format!("add({i})"));
            engine.tick(&mut page);
        }
        // A second consumer of a queued URL shares its request. A restyle and a
        // change to the page URL must preserve the original request's initiator.
        engine.eval_in_page(&mut page, "add(12); document.body.style.color = 'red'; history.pushState(null, '', '/later')");
        engine.tick(&mut page);
        assert_eq!(page.images_in_flight(), 18);
        // A loaded page asks one host for 16 at a time (six while scripts of
        // the load are to come): HTTP/2 carries them on one connection.
        for _ in 0..16 {
            requests.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(matches!(requests.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout)));
        let (_, open, signal) = broker.burst.as_ref().unwrap();
        *open.lock().unwrap() = true;
        signal.notify_all();
        settle(&engine, &mut page);
        assert_eq!(page.images_in_flight(), 0);
        assert_eq!(engine.eval_in_page(&mut page, "loaded"), "19");
        let records = broker.requests.lock().unwrap();
        assert_eq!(records.len(), 18);
        assert!(records.iter().all(|(_, _, from, client)| from.as_ref() == Some(&owner) && client.origin() == Some(owner.origin())));
    }

    #[test]
    fn head_preload_is_async_and_shared_with_dynamic_consumers() {
        let broker = Arc::new(Broker::default());
        let (started, request) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        *broker.gate.lock().unwrap() = Some((started, gate));
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader.fetcher.network_broker = Some(broker.clone());
        let owner = Url::parse_absolute(OWNER).unwrap();
        let mut page = engine.load_html(r#"<!doctype html><head>
            <script>var events = [];</script>
            <link id=warm rel=PRELOAD as=Image href="https://images.test/hold.png"
                  onload="events.push('warm')" onerror="events.push('failed')">
            </head><body>"#, owner.clone(), VP);
        request.recv_timeout(Duration::from_secs(5)).expect("the link itself requests the image");
        engine.eval_in_page(&mut page, r#"
            var other = document.createElement('link');
            other.rel = 'preload'; other.as = 'image'; other.href = 'https://images.test/hold.png';
            other.onload = () => events.push('other'); other.onerror = () => events.push('failed');
            document.head.appendChild(other);
            var img = document.createElement('img');
            img.onload = () => events.push('img'); img.src = other.href;
            document.body.appendChild(img);
        "#);
        engine.tick(&mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.length"), "0");
        release.send(()).unwrap();
        settle(&engine, &mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.sort().join(',')"), "'img,other,warm'");
        assert_eq!(engine.eval_in_page(&mut page, "img.naturalWidth"), "20");
        assert!(!page.images.contains_key(&by_id(&page, "warm")));

        // The script consumes the style mutation synchronously. A late
        // preload must still deliver its cached result, exactly once.
        engine.eval_in_page(&mut page, r#"
            var late = document.createElement('link');
            late.rel = 'preload'; late.as = 'image'; late.href = other.href;
            late.onload = () => events.push('late');
            document.head.appendChild(late);
            document.body.offsetHeight;
        "#);
        settle(&engine, &mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.join(',')"), "'img,other,warm,late'");
        assert_eq!(*broker.requests.lock().unwrap(), [("https://images.test/hold.png".to_string(), Destination::Image, Some(owner.clone()), rabbithole_engine::net::Initiator::of(&owner))]);
    }

    // Let the worker publish the decode, but don't let the page consume
    // its completion yet. A memory-pressure notification can arrive here.
    fn pending_decode(extra: &str) -> (Engine, Page, Arc<Broker>) {
        let broker = Arc::new(Broker::default());
        let (started, request) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        *broker.gate.lock().unwrap() = Some((started, gate));
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader.prefetch_images = false;
        engine.loader.fetcher.network_broker = Some(broker.clone());
        let mut page = engine.load_html(&format!(r#"<!doctype html>
            <script>var events = [];</script>
            {extra}
            <img id=i srcset="/hold.png 2x" onload="events.push('img')" onerror="events.push('error')">"#),
            Url::parse_absolute(OWNER).unwrap(), VP);
        request.recv_timeout(Duration::from_secs(5)).unwrap();
        engine.tick(&mut page);
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while engine.loader.image_cache_stats().0 == 0 {
            assert!(std::time::Instant::now() < deadline, "the image was not decoded");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!page.images.contains_key(&by_id(&page, "i")));
        (engine, page, broker)
    }

    #[test]
    fn pending_decode_survives_trim_until_all_consumers_receive_it() {
        let (engine, mut page, broker) = pending_decode(r#"
            <link rel=icon href="/hold.png">
            <link rel=preload as=image href="/hold.png" onload="events.push('link')" onerror="events.push('error')">
            <div style="background-image:url(/hold.png);height:10px"></div>"#);
        engine.loader.trim_image_cache(true);
        settle(&engine, &mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.sort().join(',')"), "'img,link'");
        let img = &page.images[&by_id(&page, "i")];
        assert_eq!((img.width, img.natural_width), (20, 10));
        assert!(Arc::ptr_eq(&img.rgba, &page.favicon().unwrap().rgba));
        assert!(Arc::ptr_eq(&img.rgba, &page.background_images.values().next().unwrap().rgba));
        assert_eq!(broker.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn pending_decode_respects_explicit_cache_invalidation() {
        let (engine, mut page, _) = pending_decode("");
        engine.loader.clear_image_cache();
        settle(&engine, &mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.join(',')"), "'error'");
        assert_eq!(page.image_info(by_id(&page, "i")).natural_width, 0);
    }

    #[test]
    fn pending_decode_is_reclaimable_when_the_page_is_dropped() {
        let (engine, page, _) = pending_decode("");
        drop(page);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while engine.loader.image_cache_stats().2 == 0 {
            assert!(std::time::Instant::now() < deadline, "cancelled page retained the decode");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(engine.loader.trim_image_cache(true), 20 * 10 * 4);
    }

    // A loader clone can prepare a page while the embedder trims its caches.
    // The second URL blocks after the loader has found the first in the cache.
    fn mixed_prefetch(html: &'static str, clear: bool) -> rabbithole_engine::LoadedPage {
        let broker = Arc::new(Broker::default());
        let (started, request) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        *broker.gate.lock().unwrap() = Some((started, gate));
        let mut loader = rabbithole_engine::Loader::new();
        loader.fetcher.network_broker = Some(broker.clone());
        let owner = Url::parse_absolute(OWNER).unwrap();
        let warm = loader.load_html("<img src='/warm.png'>", owner.clone(), VP);
        assert_eq!(warm.images.len(), 1);
        drop(warm);
        let background = loader.clone();
        let load = std::thread::spawn(move || background.load_html(html, owner, VP));
        request.recv_timeout(Duration::from_secs(5)).unwrap();
        if clear {
            loader.clear_image_cache();
        } else {
            loader.trim_image_cache(true);
        }
        release.send(()).unwrap();
        let page = load.join().unwrap();
        assert_eq!(broker.requests.lock().unwrap().len(), 2);
        page
    }

    #[test]
    fn mixed_prefetch_preserves_image_hits_during_trim() {
        let page = mixed_prefetch("<img srcset='/warm.png 2x'><img src='/hold.png'>", false);
        assert_eq!(page.images.len(), 2);
        assert_eq!(page.images[0].1.natural_width, 10);
        assert_eq!(page.images[1].1.natural_width, 20);
    }

    #[test]
    fn mixed_prefetch_preserves_css_hits_during_trim() {
        let page = mixed_prefetch("<div style='background-image:url(/warm.png),url(/hold.png)'></div>", false);
        assert_eq!(page.background_images.len(), 2);
    }

    #[test]
    fn mixed_prefetch_does_not_restore_explicitly_invalidated_hits() {
        let page = mixed_prefetch("<img src='/warm.png'><img src='/hold.png'>", true);
        assert_eq!(page.images.len(), 1);
        assert_eq!(page.doc.attr(page.images[0].0, "src"), Some("/hold.png"));
    }

    #[test]
    fn preload_reports_csp_broker_and_decode_failures_without_fake_loads() {
        let broker = Arc::new(Broker::default());
        let mut engine = Engine::new_bundled_fonts_only();
        engine.loader.prefetch_images = false;
        engine.loader.fetcher.network_broker = Some(broker.clone());
        let mut page = engine.load_html(r#"<!doctype html>
            <meta http-equiv="Content-Security-Policy" content="img-src https://images.test">
            <script>var events = [];</script>
            <link rel=preload as=image href="https://outside.test/no" onerror="events.push('csp')" onload="events.push('unexpected')">
            <link rel=preload as=image href="https://images.test/refused" onerror="events.push('orb')" onload="events.push('unexpected')">
            <link rel=preload as=image href="https://images.test/bad" onerror="events.push('decode')" onload="events.push('unexpected')">
            <link rel=preload as=image href="https://images.test/unused" media="(max-width: 1px)" onload="events.push('unexpected')">
            <link rel=preload as=image href="https://images.test/disabled" disabled>
            <link rel=preload as=image href="https://images.test/cors" crossorigin>
            <link rel=preload as=image href="https://images.test/integrity" integrity="sha256-invalid">
            <body>"#, Url::parse_absolute(OWNER).unwrap(), VP);
        settle(&engine, &mut page);
        assert_eq!(engine.eval_in_page(&mut page, "events.sort().join(',')"), "'csp,decode,orb'");
        let mut requests = broker.requests.lock().unwrap().iter().map(|r| r.0.clone()).collect::<Vec<_>>();
        requests.sort();
        assert_eq!(requests, ["https://images.test/bad", "https://images.test/refused"]);
        assert_eq!(*broker.blocked.lock().unwrap(), ["/refused"]);
    }
}

// ---------------------------------------------------------------- deferral
// Images without `loading=lazy` that are far from the viewport wait for
// scrolling (docs/image-memory.md).

/// `n` filler blocks of 100px, then the markup.
fn far_page(markup: &str) -> String {
    format!(r#"<body style="margin:0"><div style="height:9000px"></div>{markup}</body>"#)
}

fn engine_without_prefetch() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.prefetch_images = false;
    engine.loader.defer_offscreen_images = true;
    engine
}

fn eval(engine: &Engine, page: &mut Page, js: &str) -> String {
    engine.eval_in_page(page, js)
}

#[test]
fn far_eager_image_waits_for_scroll() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let far = by_id(&page, "far");
    assert!(!page.images.contains_key(&far), "far eager image must not load");
    assert_eq!(eval(&engine, &mut page, "document.getElementById('far').complete"), "false");
    assert_eq!(eval(&engine, &mut page, "document.getElementById('far').naturalWidth"), "0");
    // The box keeps its attribute size while it waits (no layout shift).
    assert_eq!(page.rect_of(far).map(|r| (r.w, r.h)), Some((20.0, 10.0)));
    engine.set_page_scroll(&mut page, 0.0, 8000.0);
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&far), "the image loads when it comes near");
    assert_eq!(eval(&engine, &mut page, "document.getElementById('far').complete"), "true");
    assert_eq!(eval(&engine, &mut page, "document.getElementById('far').naturalWidth"), "20");
}

#[test]
fn deferral_switch_loads_far_images() {
    let mut engine = engine_without_prefetch();
    engine.loader.defer_offscreen_images = false;
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&by_id(&page, "far")));
}

#[test]
fn near_and_eager_attribute_images_load_at_once() {
    let mut engine = engine_without_prefetch();
    let html = r#"<body style="margin:0"><img id=near src="red_20x10.png" width=20 height=10>
        <div style="height:9000px"></div><img id=eager loading=eager src="red_20x10.png" width=20 height=10></body>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&by_id(&page, "near")));
    assert!(page.images.contains_key(&by_id(&page, "eager")), "loading=eager is never deferred");
}

#[test]
fn deferred_image_does_not_block_window_load() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10><script>
        const far = document.getElementById('far');
        far.onload = () => { document.title += ',far'; };
        window.onload = () => { document.title = 'window'; };
        </script>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    assert_eq!(page.title, "window", "load fired without the far image");
    engine.set_page_scroll(&mut page, 0.0, 8000.0);
    settle(&engine, &mut page);
    assert_eq!(page.title, "window,far", "its own load event fires once it loads");
}

#[test]
fn decode_loads_a_deferred_image() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10><script>
        document.getElementById('far').decode().then(() => { document.title = 'decoded'; }, () => { document.title = 'failed'; });
        </script>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    settle(&engine, &mut page);
    assert_eq!(page.title, "decoded");
    assert!(page.images.contains_key(&by_id(&page, "far")));
}

#[test]
fn loading_eager_forces_a_deferred_image() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let far = by_id(&page, "far");
    assert!(!page.images.contains_key(&far));
    eval(&engine, &mut page, "document.getElementById('far').loading = 'eager'");
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&far), "changing loading to eager starts the load");
}

#[test]
fn new_image_is_never_deferred_and_script_src_follows_position() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far width=20 height=10><script>
        var loose = new Image();
        loose.onload = () => { document.title = 'loose ' + loose.naturalWidth; };
        loose.src = 'blue_40x20.png';
        document.getElementById('far').src = 'red_20x10.png';
        </script>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    assert_eq!(page.title, "loose 40", "an image outside the document loads");
    let far = by_id(&page, "far");
    assert!(!page.images.contains_key(&far), "a src set by script defers by position too");
    engine.set_page_scroll(&mut page, 0.0, 8000.0);
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&far));
}

#[test]
fn images_never_in_the_document_fire_load_and_error_with_deferral_on() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<script>
        window.log = [];
        var ok = new Image();
        ok.onload = () => log.push('new-ok:' + ok.naturalWidth);
        ok.onerror = () => log.push('new-ok-error');
        ok.src = 'blue_40x20.png';
        var bad = new Image();
        bad.onload = () => log.push('new-bad-load');
        bad.onerror = () => log.push('new-bad-error');
        bad.src = 'does-not-exist.png';
        var det = document.createElement('img');
        det.onload = () => log.push('detached-ok:' + det.naturalWidth);
        det.onerror = () => log.push('detached-ok-error');
        det.src = 'red_20x10.png';
        var detbad = document.createElement('img');
        detbad.onload = () => log.push('detached-bad-load');
        detbad.onerror = () => log.push('detached-bad-error');
        detbad.src = 'does-not-exist.png';
        </script>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let log = eval(&engine, &mut page, "log.sort().join(',')");
    assert_eq!(log, "'detached-bad-error,detached-ok:20,new-bad-error,new-ok:40'");
}

#[test]
fn connected_far_image_is_still_deferred_next_to_detached_ones() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10><script>
        window.log = [];
        var loose = new Image();
        loose.onload = () => log.push('loose');
        loose.src = 'blue_40x20.png';
        </script>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    assert_eq!(eval(&engine, &mut page, "log.join(',')"), "'loose'");
    assert!(!page.images.contains_key(&by_id(&page, "far")), "the connected far image still waits");
}

#[test]
fn far_background_image_waits_for_scroll() {
    let mut engine = engine_without_prefetch();
    let html = r#"<body style="margin:0"><div style="height:9000px"></div>
        <div id=bg style="height:100px;background:url(blue_40x20.png)"></div></body>"#;
    let mut page = engine.load_html(html, base(), VP);
    settle(&engine, &mut page);
    assert!(page.background_images.is_empty(), "a far background is not fetched");
    engine.set_page_scroll(&mut page, 0.0, 8500.0);
    settle(&engine, &mut page);
    assert_eq!(page.background_images.len(), 1, "it loads when its box comes near");
}

/// Offsets of every element with an id.
fn positions(page: &Page) -> Vec<(String, (f32, f32, f32, f32))> {
    page.doc.descendants(Document::ROOT).filter_map(|n| {
        let id = page.doc.attr(n, "id")?.to_string();
        let r = page.rect_of(n)?;
        Some((id, (r.x, r.y, r.w, r.h)))
    }).collect()
}

#[test]
fn layout_is_the_same_with_and_without_deferral() {
    let mut html = String::from(r#"<body style="margin:0">"#);
    for i in 0..40 {
        // Half the images carry width/height, half take their size from the file.
        let img = if i % 2 == 0 { r#"<img src="red_20x10.png" width=20 height=10>"# } else { r#"<img src="blue_40x20.png" width=40 height=20 style="display:block">"# };
        html.push_str(&format!(r#"<div id=m{i} style="height:300px">{img}</div>"#));
    }
    html.push_str(r#"<p id=end>end</p></body>"#);
    let mut with = engine_without_prefetch();
    let mut page_with = with.load_html(&html, base(), VP);
    settle(&with, &mut page_with);
    let waiting = page_with.images.len();
    assert!(waiting < 40, "some images wait ({waiting} loaded)");
    // Same sizes once everything loaded.
    with.load_images_for_capture(&mut page_with, None);
    settle(&with, &mut page_with);
    assert_eq!(page_with.images.len(), 40);
    let mut without = engine_without_prefetch();
    without.loader.defer_offscreen_images = false;
    let mut page_without = without.load_html(&html, base(), VP);
    settle(&without, &mut page_without);
    assert_eq!(positions(&page_with), positions(&page_without));
}

#[test]
fn layout_before_loading_matches_the_attribute_sizes() {
    let mut html = String::from(r#"<body style="margin:0">"#);
    for i in 0..30 {
        html.push_str(&format!(r#"<div id=m{i}><img src="red_20x10.png" width=20 height=10 style="display:block"></div>"#));
    }
    html.push_str(r#"<p id=end>end</p></body>"#);
    let mut with = engine_without_prefetch();
    let mut deferred = with.load_html(&html, base(), VP);
    settle(&with, &mut deferred);
    let mut off = engine_without_prefetch();
    off.loader.defer_offscreen_images = false;
    let mut eager = off.load_html(&html, base(), VP);
    settle(&off, &mut eager);
    assert_eq!(positions(&deferred), positions(&eager));
}

#[test]
fn prefetch_loads_only_the_first_images_when_deferring() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.defer_offscreen_images = true;
    let mut html = String::from(r#"<body style="margin:0">"#);
    for i in 0..30 {
        html.push_str(&format!(r#"<div style="height:700px"><img id=i{i} src="red_20x10.png" width=20 height=10></div>"#));
    }
    html.push_str("</body>");
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let loaded = page.images.len();
    assert!(loaded >= 1 && loaded < 30, "only near and first images load ({loaded})");
    let last = by_id(&page, "i29");
    assert!(!page.images.contains_key(&last));
    engine.loader.defer_offscreen_images = false;
    let mut all = engine.load_html(&html, base(), VP);
    settle(&engine, &mut all);
    assert_eq!(all.images.len(), 30);
}

#[test]
fn page_files_load_and_defer() {
    // The synthetic pages in tests/pages/image-deferral.
    let dir = format!("{}/../../tests/pages/image-deferral/", env!("CARGO_MANIFEST_DIR"));
    let html = std::fs::read_to_string(format!("{dir}long.html")).unwrap();
    let base = Url::parse(&format!("file://{dir}long.html")).unwrap();
    let mut engine = engine_without_prefetch();
    let mut page = engine.load_html(&html, base, VP);
    settle(&engine, &mut page);
    assert!(page.images.len() < 20, "{} of 200 images loaded", page.images.len());
    let last = by_id(&page, "i199");
    assert!(!page.images.contains_key(&last));
}

// ------------------------------------------------------------ dropped pixels

fn big_png(color: [u8; 4]) -> String {
    // One file per call: tests run in parallel threads of one process and one
    // test must not rewrite the file another is still decoding.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!("rh-big-{}-{}.png", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut img = image::RgbaImage::new(600, 600);
    for p in img.pixels_mut() {
        *p = image::Rgba(color);
    }
    img.save(&path).unwrap();
    format!("file://{}", path.display())
}

/// Tick until the display variants being made have been applied.
fn settle_variants(engine: &Engine, page: &mut Page) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let _ = engine.tick(page);
        if (page.images_in_flight() == 0 && engine.image_variants_in_flight(page) == 0) || std::time::Instant::now() > deadline {
            let _ = engine.tick(page);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn far_pixels_are_dropped_and_come_back() {
    let near = big_png([200, 0, 0, 255]);
    let far = big_png([0, 0, 200, 255]);
    let mut engine = engine_without_prefetch();
    let html = format!(r#"<body style="margin:0"><img id=a src="{near}" width=600 height=600 style="display:block">
        <div style="height:12000px"></div><img id=b src="{far}" width=600 height=600 style="display:block"></body>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle_variants(&engine, &mut page);
    let (a, b) = (by_id(&page, "a"), by_id(&page, "b"));
    assert_eq!(page.images.get(&a).map(|i| i.width), Some(600));
    assert!(!page.images.contains_key(&b), "the far image is not loaded");
    // Scrolling away: the first image's pixels go, the second loads.
    engine.set_page_scroll(&mut page, 0.0, 12000.0);
    settle_variants(&engine, &mut page);
    settle_variants(&engine, &mut page);
    assert!(page.images.get(&a).is_some_and(|i| i.width <= 16 && i.natural_width == 600), "far pixels dropped: {:?}", page.images.get(&a).map(|i| i.width));
    assert_eq!(page.images.get(&b).map(|i| i.width), Some(600));
    assert_eq!(page.rect_of(a).map(|r| (r.w, r.h)), Some((600.0, 600.0)), "layout unchanged");
    // A little back and forth within the band does not thrash.
    engine.set_page_scroll(&mut page, 0.0, 11500.0);
    settle_variants(&engine, &mut page);
    assert!(page.images.get(&a).is_some_and(|i| i.width <= 16));
    assert_eq!(page.images.get(&b).map(|i| i.width), Some(600));
    // Back near the first one: its pixels return.
    engine.set_page_scroll(&mut page, 0.0, 0.0);
    settle_variants(&engine, &mut page);
    settle_variants(&engine, &mut page);
    assert_eq!(page.images.get(&a).map(|i| i.width), Some(600));
}

/// A page out of view keeps the pixels of what its screen shows and the encoded
/// bytes of the rest, more of them than one batch takes; the shared cache does
/// not hand the placeholders to other pages.
#[test]
fn a_page_out_of_view_keeps_only_the_images_on_its_screen() {
    const FAR: usize = 30;
    let mut engine = engine_without_prefetch();
    // As in the browser: every image loads with the page.
    engine.loader.defer_offscreen_images = false;
    let mut html = format!(r#"<body style="margin:0"><img id=near src="{}" width=600 height=600 style="display:block"><div style="height:2000px"></div>"#, big_png([200, 0, 0, 255]));
    for n in 0..FAR {
        html += &format!(r#"<img id=f{n} src="{}" width=600 height=600 style="display:block">"#, big_png([0, n as u8, 200, 255]));
    }
    let mut page = engine.load_html(&html, base(), VP);
    settle_variants(&engine, &mut page);
    let near = by_id(&page, "near");
    let far: Vec<_> = (0..FAR).map(|n| by_id(&page, &format!("f{n}"))).collect();
    fn width(page: &Page, id: &NodeId) -> Option<u32> { page.images.get(id).map(|i| i.width) }
    assert!(far.iter().all(|id| width(&page, id) == Some(600)), "loaded");
    let full = page.memory_report().image_bytes;

    engine.rest_images(&mut page, true);
    settle_variants(&engine, &mut page);
    assert_eq!(width(&page, &near), Some(600), "on the screen");
    let gone = far.iter().filter(|id| width(&page, id).is_some_and(|w| w <= 16)).count();
    assert_eq!(gone, FAR, "far ones without pixels");
    assert!(page.images.get(&far[0]).is_some_and(|i| i.natural_width == 600) && page.rect_of(far[0]).map(|r| r.h) == Some(600.0), "same layout");
    let rested = page.memory_report().image_bytes;
    assert!(rested * 5 < full, "{rested} of {full} bytes");
    let (_, cached, _, _) = engine.loader.image_cache_stats();
    assert!(cached <= full / 5, "the cache lets go as well: {cached}");
    // Another page with the same picture gets the picture.
    let src = html.split("id=f3 src=\"").nth(1).unwrap().split('"').next().unwrap();
    let mut other = engine.load_html(&format!(r#"<body style="margin:0"><img id=x src="{src}" width=600 height=600>"#), base(), VP);
    settle_variants(&engine, &mut other);
    assert_eq!(width(&other, &by_id(&other, "x")), Some(600));

    engine.rest_images(&mut page, false);
    settle_variants(&engine, &mut page);
    assert!(far.iter().all(|id| width(&page, id) == Some(600)), "back in view all are whole again");
}

/// The same page in one tab after another: when the first goes to rest, the third
/// takes the pictures the second shows. Once no page shows them the cache lets go of them.
#[test]
fn a_page_at_rest_leaves_its_images_to_the_tabs_that_show_them() {
    const FAR: usize = 20;
    let mut engine = engine_without_prefetch();
    engine.loader.defer_offscreen_images = false;
    let mut html = r#"<body style="margin:0"><div style="height:3000px"></div>"#.to_string();
    for n in 0..FAR {
        html += &format!(r#"<img id=f{n} src="{}" width=600 height=600 style="display:block">"#, big_png([7, n as u8, 200, 255]));
    }
    let open = |engine: &mut Engine| {
        let mut page = engine.load_html(&html, base(), VP);
        settle_variants(engine, &mut page);
        page
    };
    let far = |page: &Page| -> Vec<_> { (0..FAR).map(|n| page.images[&by_id(page, &format!("f{n}"))].clone()).collect() };
    let shared = |a: &Page, b: &Page| far(a).iter().zip(far(b)).filter(|(a, b)| std::sync::Arc::ptr_eq(a, b)).count();
    let rest = |engine: &Engine, page: &mut Page| {
        engine.rest_images(page, true);
        settle_variants(engine, page);
        assert!(far(page).iter().all(|i| i.width <= 16), "no pixels at rest");
    };
    let cached = |engine: &Engine| engine.loader.image_cache_stats().1;
    let mut first = open(&mut engine);
    let second = open(&mut engine);
    assert_eq!(shared(&first, &second), FAR);
    rest(&engine, &mut first);
    let mut third = open(&mut engine);
    assert_eq!(shared(&second, &third), FAR, "one copy of each, decoded once");
    assert!(far(&third).iter().all(|i| i.width == 600));
    assert!(cached(&engine) >= FAR * 600 * 600 * 4);
    // The last two that show them: one rests, the other is closed.
    rest(&engine, &mut third);
    assert!(cached(&engine) >= FAR * 600 * 600 * 4, "the second still shows them");
    drop(second);
    engine.loader.forget_unused_images();
    assert!(cached(&engine) < 600 * 600 * 4, "after the last is closed: {}", cached(&engine));
    // And the other way round: the last one rests.
    let mut fourth = open(&mut engine);
    assert!(cached(&engine) >= FAR * 600 * 600 * 4);
    rest(&engine, &mut fourth);
    assert!(cached(&engine) < 600 * 600 * 4, "after the last rests: {}", cached(&engine));
}

#[test]
fn script_read_images_keep_their_pixels() {
    let near = big_png([0, 200, 0, 255]);
    let mut engine = engine_without_prefetch();
    let html = format!(r#"<body style="margin:0"><img id=a src="{near}" width=600 height=600 style="display:block">
        <div style="height:12000px"></div><canvas id=c width=10 height=10></canvas><script>
        window.onload = () => {{ document.getElementById('c').getContext('2d').drawImage(document.getElementById('a'), 0, 0, 10, 10); }};
        </script></body>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle_variants(&engine, &mut page);
    engine.set_page_scroll(&mut page, 0.0, 12000.0);
    settle_variants(&engine, &mut page);
    settle_variants(&engine, &mut page);
    let a = by_id(&page, "a");
    assert_eq!(page.images.get(&a).map(|i| i.width), Some(600), "an image a script read stays full");
}

#[test]
fn capture_loads_far_images() {
    let mut engine = engine_without_prefetch();
    let html = far_page(r#"<img id=far src="red_20x10.png" width=20 height=10>"#);
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let far = by_id(&page, "far");
    assert!(!page.images.contains_key(&far));
    let rect = page.rect_of(far).unwrap();
    engine.load_images_for_capture(&mut page, Some(rect));
    settle(&engine, &mut page);
    assert!(page.images.contains_key(&far), "an element capture loads the images in its region");
}

// ---- animated pictures: repainting only the damage equals a fresh paint ----

fn gif_for_damage(tag: &str) -> std::path::PathBuf {
    use image::codecs::gif::{GifEncoder, Repeat};
    let path = std::env::temp_dir().join(format!("rh-anim-dd-{tag}-{}.gif", std::process::id()));
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for c in [[255u8, 0, 0, 255], [0, 200, 0, 255], [0, 0, 255, 255]] {
            let mut b = image::RgbaImage::new(40, 30);
            for (x, y, p) in b.enumerate_pixels_mut() {
                *p = image::Rgba([c[0].wrapping_add((x * 3) as u8), c[1].wrapping_add((y * 5) as u8), c[2], 255]);
            }
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(40, 1))).unwrap();
        }
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

#[derive(Clone, Copy)]
enum Via {
    Damage(f32),
    Scrolled,
}

/// Load `body` (`{G}` is the picture's URL), let the picture advance a few
/// times and, after every advance, repaint only the damage: the canvas must
/// equal a fresh paint.
fn damage_repaint_equals_fresh_paint(tag: &str, body: &str, via: Via) -> Result<(), String> {
    let path = gif_for_damage(tag);
    // Forward slashes: in an unquoted `url()` a Windows path's backslashes are CSS escapes.
    let url = format!("file://{}", path.display().to_string().replace('\\', "/"));
    let html = format!("<body style='margin:0;background:#dde'>{}", body.replace("{G}", &url));
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(&html, base(), VP);
    let scale = match via { Via::Damage(s) => s, Via::Scrolled => 1.0 };
    let (w, h) = ((800.0 * scale) as u32, (600.0 * scale) as u32);
    let mut canvas = rabbithole_engine::gfx::Canvas::new(w, h);
    let paint = |engine: &Engine, page: &mut Page, canvas: &mut rabbithole_engine::gfx::Canvas, first: bool| match via {
        Via::Damage(s) => { engine.render_damage_scaled(page, canvas, s); }
        Via::Scrolled if first => { engine.render_damage(page, canvas); }
        Via::Scrolled => { engine.render_scrolled(page, canvas, (0.0, 0.0)); }
    };
    let _ = engine.tick(&mut page);
    paint(&engine, &mut page, &mut canvas, true);
    let mut advances = 0;
    for _ in 0..4 {
        let t0 = std::time::Instant::now();
        let mut moved = false;
        while !moved && t0.elapsed() < std::time::Duration::from_secs(2) {
            std::thread::sleep(std::time::Duration::from_millis(15));
            moved = engine.tick(&mut page).relayout;
        }
        if !moved { break; }
        advances += 1;
        let predicted = engine.paint_damage_since(&mut page, (0.0, 0.0));
        paint(&engine, &mut page, &mut canvas, false);
        let mut fresh = rabbithole_engine::gfx::Canvas::new(w, h);
        engine.render_scaled(&page, &mut fresh, 0.0, 0.0, scale);
        let bad = canvas.data.iter().zip(&fresh.data).filter(|(a, b)| a != b).count();
        if bad != 0 {
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
            for (i, (a, b)) in canvas.data.iter().zip(&fresh.data).enumerate() {
                if a != b {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y);
                }
            }
            let _ = std::fs::remove_file(&path);
            return Err(format!("{tag}: {bad} pixels differ from a fresh paint after advance {advances}; differing box ({x0},{y0})-({x1},{y1}); damage before the paint (css px) {predicted:?}"));
        }
    }
    let _ = std::fs::remove_file(&path);
    if advances < 3 {
        return Err(format!("{tag}: the picture advanced only {advances} times"));
    }
    Ok(())
}

fn all_ok(results: Vec<Result<(), String>>) {
    let errors: Vec<String> = results.into_iter().filter_map(|r| r.err()).collect();
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

const DAMAGE_PAGES: &[(&str, &str)] = &[
    ("plain", "<img width=40 height=30 style='display:block;margin:20px 60px' src='{G}'>"),
    ("rotate", "<div style='margin:60px;width:40px;height:30px;transform:rotate(20deg)'><img width=40 height=30 src='{G}'></div>"),
    ("opacity", "<div style='margin:40px;opacity:.5'><img width=40 height=30 style='display:block' src='{G}'></div>"),
    ("background", "<div style='margin:40px;width:200px;height:100px;background:url({G}) repeat'></div>"),
    ("twice", "<img width=40 height=30 style='display:block;margin:20px' src='{G}'><img width=40 height=30 style='display:block;margin:20px 120px' src='{G}'>"),
    ("blur", "<div style='margin:40px;width:60px;height:40px;filter:blur(4px)'><img width=40 height=30 style='display:block' src='{G}'></div>"),
    ("backdrop", "<img width=40 height=30 style='position:absolute;left:50px;top:10px' src='{G}'><div style='position:absolute;left:0;top:0;width:200px;height:60px;backdrop-filter:blur(6px)'></div>"),
    ("blend", "<div style='margin:40px;background:#c33;width:80px;height:60px;position:relative'><img width=40 height=30 style='display:block' src='{G}'><div style='position:absolute;left:10px;top:10px;width:60px;height:40px;background:#3c3;mix-blend-mode:difference'></div></div>"),
    ("transform3d", "<div style='margin:40px;width:60px;height:40px;transform:rotateY(30deg)'><img width=40 height=30 style='display:block' src='{G}'></div><p style='margin:20px'>below</p>"),
];

#[test]
fn animated_picture_damage_repaint_equals_a_fresh_paint() {
    all_ok(DAMAGE_PAGES.iter().map(|(tag, body)| damage_repaint_equals_fresh_paint(tag, body, Via::Damage(1.0))).collect());
}

#[test]
fn animated_picture_damage_repaint_equals_a_fresh_paint_when_scaled() {
    let mut results = Vec::new();
    for scale in [1.5f32, 2.0, 2.625, 3.0] {
        for (tag, body) in DAMAGE_PAGES {
            results.push(damage_repaint_equals_fresh_paint(&format!("{tag}@{scale}"), body, Via::Damage(scale)));
        }
    }
    all_ok(results);
}

#[test]
fn animated_picture_damage_repaint_equals_a_fresh_paint_after_a_scroll_step() {
    all_ok(DAMAGE_PAGES.iter().map(|(tag, body)| damage_repaint_equals_fresh_paint(&format!("{tag}-r"), body, Via::Scrolled)).collect());
}

/// A transform in the list whose own pictures do not change must not make
/// every frame of a picture elsewhere a full repaint.
#[test]
fn a_3d_box_elsewhere_does_not_turn_a_frame_into_a_full_repaint() {
    use rabbithole_layout::picture_display_list_damage as damage;
    let path = gif_for_damage("t3d");
    let html = format!("<body style='margin:0'><div style='width:60px;height:40px;transform:rotateY(30deg)'>3d</div><img id=g width=40 height=30 style='display:block;margin:100px' src='file://{}'>", path.display());
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(&html, base(), VP);
    let g = by_id(&page, "g");
    let img = page.images.get(&g).cloned().expect("gif loaded");
    let want = std::sync::Arc::as_ptr(&img) as usize;
    let d = damage(&page.display_list, (0.0, 0.0), |i| i as *const _ as usize == want).expect("known damage");
    assert!(!d.is_empty() && d.iter().map(|r| r.w * r.h).sum::<f32>() < 60.0 * 50.0, "{d:?}");
    let _ = std::fs::remove_file(&path);
}

/// Control without animation: a static picture under `transform` painted
/// again because its box's style changed. Returns the pixels that differ
/// between the damage repaint and a fresh paint.
fn static_transformed_damage_mismatch(transform: &str, scale: f32) -> usize {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<body style='margin:0;background:#dde'><div id=b style='margin:40px;width:40px;height:30px;background:#c33;transform:{transform}'><img width=40 height=30 src='red_20x10.png'></div><p style='margin:20px'>below</p>");
    let mut page = engine.load_html(&html, base(), VP);
    let (w, h) = ((800.0 * scale) as u32, (600.0 * scale) as u32);
    let mut canvas = rabbithole_engine::gfx::Canvas::new(w, h);
    engine.render_damage_scaled(&mut page, &mut canvas, scale);
    engine.eval_in_page(&mut page, "document.getElementById('b').style.background='#3c3'; 1");
    let _ = engine.tick(&mut page);
    engine.render_damage_scaled(&mut page, &mut canvas, scale);
    let mut fresh = rabbithole_engine::gfx::Canvas::new(w, h);
    engine.render_scaled(&page, &mut fresh, 0.0, 0.0, scale);
    let (mut x0, mut y0, mut x1, mut y1, mut n) = (u32::MAX, u32::MAX, 0, 0, 0usize);
    for (i, (a, b)) in canvas.data.iter().zip(&fresh.data).enumerate() {
        if a != b {
            let (x, y) = (i as u32 % w, i as u32 / w);
            x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); n += 1;
        }
    }
    if n != 0 { eprintln!("DIFFBOX {transform}@{scale}: {n} px, box ({x0},{y0})-({x1},{y1})"); }
    n
}

/// A damage repaint of transformed content equals a fresh paint at every scale.
#[test]
fn static_transformed_pictures_repaint_like_a_fresh_paint_at_these_scales() {
    let mut errors = Vec::new();
    for scale in [1.0f32, 1.5, 2.0, 2.625, 3.0] {
        for t in ["rotate(20deg)", "rotateY(30deg)", "skew(15deg, 5deg)", "scale(1.3)"] {
            let n = static_transformed_damage_mismatch(t, scale);
            if n != 0 {
                errors.push(format!("{t}@{scale}: {n} pixels differ from a fresh paint"));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

/// `complete`, `decode()` and `load` all say that the picture is here: its
/// natural size and its box are too, for one at hand and for a new one.
#[test]
fn an_image_that_is_here_has_its_size() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let cached = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACgAAAAUCAIAAABwJOjsAAAAI0lEQVR4nGNgYPg/QGjU4lGLRy0etXjU4lGLRy0etXjEWAwAQ+AdDhn7GVoAAAAASUVORK5CYII=";
    let html = format!("<!doctype html><style>.new {{ display: block }}</style><img id=first src='{cached}'><script>
        const size = i => [i.complete, i.naturalWidth, i.getBoundingClientRect().width, i.offsetHeight].join('/');
        const log = {{}};
        function add(name, src, set) {{
            const i = new Image(), seen = log[name] = {{ loads: 0, now: '' }};
            i.className = 'new';
            i.onload = () => {{ seen.loads++; seen.load = size(i); }};
            set(i, src); document.body.append(i);
            if (i.complete) seen.now = size(i);
            i.decode().then(() => {{ seen.decode = size(i); }}, () => {{ seen.decode = 'failed'; }});
            return i;
        }}
        const src = (i, s) => {{ i.src = s; }}, srcset = (i, s) => {{ i.srcset = s + ' 2x'; }};
        const of = name => [log[name].now, log[name].decode, log[name].load, log[name].loads].join();
    </script>");
    let mut page = engine.load_html(&html, base(), VP);
    settle(&engine, &mut page);
    let text = |page: &mut Page, js: &str| eval(&engine, page, js).trim_matches(|c| c == '\'' || c == '"').to_string();
    text(&mut page, &format!("add('cached', '{cached}', src); add('dense', '{cached}', srcset); add('new', 'red_20x10.png', src); 0"));
    settle(&engine, &mut page);
    let here = |size: &str| format!("{size},{size},{size},1");
    assert_eq!(text(&mut page, "of('cached')"), here("true/40/40/20"));
    assert_eq!(text(&mut page, "of('dense')"), here("true/20/20/10"));
    // (A new one is not complete yet when it is added.)
    assert_eq!(text(&mut page, "of('new')"), ",true/20/20/10,true/20/20/10,1");
    // The same element with another picture at hand, then with the first again.
    let turns = text(&mut page, &format!("(() => {{ const i = document.getElementById('first'), out = [];
        i.srcset = '{cached} 2x'; out.push(size(i)); i.removeAttribute('srcset'); out.push(size(i)); return out.join(); }})()"));
    assert_eq!(turns, "true/20/20/10,true/40/40/20");
}
