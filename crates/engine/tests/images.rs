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
