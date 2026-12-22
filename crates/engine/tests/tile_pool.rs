//! Tiles rastered in the raster pool are the tiles rastered one after the
//! other on the tab thread, with 1, 2 and 4 pool threads and on every run,
//! on the tile fixtures and the reftest fixtures at scale 1 and 2.625; and
//! an animated picture does not tear between the tiles of one paint.

use rabbithole_engine::layout::paint::parallel::{raster_tiles, TileJob, TileSource};
use rabbithole_engine::layout::paint::pool::{Priority, RasterPool};
use rabbithole_engine::layout::paint::{compare, raster_tile_indexed, raster_whole, TileRect, TileView, TILE_SIZE};
use rabbithole_engine::layout::ItemIndex;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use rabbithole_gfx::Canvas;
use std::path::PathBuf;
use std::time::Duration;

fn engine() -> Engine {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = false;
    engine.loader.load_scripts = false;
    engine
}

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn html_files(dir: &PathBuf, skip_refs: bool) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("fixtures")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "html"))
        .filter(|p| !skip_refs || !p.file_name().unwrap().to_string_lossy().ends_with("-ref.html"))
        .collect();
    files.sort();
    files
}

fn grid(w: u32, h: u32) -> Vec<TileJob> {
    let mut jobs = Vec::new();
    let prio = [Priority::Fixed, Priority::Visible, Priority::Ahead, Priority::Behind];
    let (mut y, mut n) = (0, 0usize);
    while y < h {
        let th = TILE_SIZE.min(h - y);
        let mut x = 0;
        while x < w {
            let tw = TILE_SIZE.min(w - x);
            jobs.push(TileJob { rect: TileRect::new(x as i32, y as i32, tw, th), priority: prio[n % 4] });
            n += 1;
            x += tw;
        }
        y += th;
    }
    jobs
}

fn stitch(w: u32, h: u32, tiles: &[(TileRect, std::sync::Arc<Vec<u32>>)]) -> Canvas {
    let mut out = Canvas::new(w, h);
    for (r, px) in tiles {
        for row in 0..r.h as usize {
            let src = &px[row * r.w as usize..(row + 1) * r.w as usize];
            let dst = (r.y as usize + row) * w as usize + r.x as usize;
            out.data[dst..dst + r.w as usize].copy_from_slice(src);
        }
    }
    out
}

/// Returns (pages, tiles) checked.
fn check(files: &[PathBuf], viewport: Viewport, max_height: f32, scales: &[f32], pools: &[RasterPool], runs: usize) -> (usize, usize) {
    let mut engine = engine();
    let (mut pages, mut tiles) = (0, 0);
    for file in files {
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        let url = format!("file://{}", file.to_string_lossy().replace('\\', "/"));
        let Ok(mut page) = engine.load(&url, viewport) else { continue };
        engine.settle_for_snapshot(&mut page, Duration::from_secs(2));
        let items = &page.display_list.items;
        let index = ItemIndex::build(&page.display_list);
        for &scale in scales {
            let css_h = page.layout.height.max(1.0).min(max_height).max(1.0);
            let (w, h) = ((page.viewport.width.max(1.0) * scale).ceil() as u32, (css_h * scale).ceil() as u32);
            let view = TileView { scale, scroll: (0.0, 0.0), fixed_origin: (0.0, 0.0), background: page.background, layer_shift: None };
            let jobs = grid(w, h);
            let sequential: Vec<_> = jobs.iter().map(|j| (j.rect, std::sync::Arc::new(raster_tile_indexed(items, &index, j.rect, &view, &*page.fonts).data))).collect();
            let seq = stitch(w, h, &sequential);
            let whole = raster_whole(items, w, h, &view, &*page.fonts);
            // Tiles against the whole paint: the known bounded differences are
            // the golden test's business; the pool must not change them.
            let seq_vs_whole = compare(&whole, &seq);
            let src = TileSource { items, index: Some(&index), view, fast: None };
            for pool in pools {
                for run in 0..runs {
                    let (done, report) = raster_tiles(pool, &src, &page.fonts, &jobs);
                    assert_eq!((report.misses, report.failed, report.redone_with_context), (0, 0, false), "{name} scale {scale}: {report:?}");
                    let got: Vec<_> = done.iter().map(|d| (d.rect, d.pixels.clone().expect("tile"))).collect();
                    for (g, s) in got.iter().zip(&sequential) {
                        assert!(g.1 == s.1, "{name} scale {scale} {} threads run {run}: tile {:?} differs from the sequential raster", pool.threads(), g.0);
                    }
                    let par = stitch(w, h, &got);
                    assert_eq!(compare(&whole, &par), seq_vs_whole, "{name} scale {scale}: parallel against the whole paint");
                    tiles += jobs.len();
                }
            }
            pages += 1;
        }
    }
    (pages, tiles)
}

#[test]
fn pool_tiles_equal_sequential_tiles_on_the_tile_fixtures() {
    let files = html_files(&dir("tiles"), false);
    assert!(files.len() >= 15);
    let pools = [RasterPool::new(1), RasterPool::new(2), RasterPool::new(4)];
    let (pages, tiles) = check(&files, Viewport { width: 320.0, height: 400.0 }, 700.0, &[1.0, 2.625], &pools, 3);
    println!("TILE_POOL fixtures pages={pages} tiles={tiles} stats={:?}", pools.iter().map(|p| p.stats()).collect::<Vec<_>>());
    assert!(pages >= 30 && tiles > 300);
    assert!(pools.iter().all(|p| p.stats().by_pool > 0), "pool threads did work");
}

#[test]
fn pool_tiles_equal_sequential_tiles_on_the_reftest_fixtures() {
    let files = html_files(&dir("reftests"), true);
    assert!(files.len() >= 20);
    let pools = [RasterPool::new(1), RasterPool::new(2), RasterPool::new(4)];
    let (pages, tiles) = check(&files, Viewport { width: 800.0, height: 600.0 }, 600.0, &[1.0, 2.625], &pools, 2);
    println!("TILE_POOL reftests pages={pages} tiles={tiles}");
    assert!(pages >= 40 && tiles > 300);
}

fn gif(path: &std::path::Path, seed: u8) {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut bytes = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut bytes);
        enc.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..4u8 {
            let mut b = image::RgbaImage::new(60, 40);
            for p in b.pixels_mut() {
                *p = image::Rgba([seed.wrapping_add(i * 60), i * 40, 200, 255]);
            }
            enc.encode_frame(image::Frame::from_parts(b, 0, 0, image::Delay::from_numer_denom_ms(30, 1))).unwrap();
        }
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn animated_pictures_do_not_tear_between_the_tiles_of_one_paint() {
    let mut engine = engine();
    let mut html = String::from("<!doctype html><body style='margin:0'>");
    let mut files = Vec::new();
    for i in 0..6 {
        let p = std::env::temp_dir().join(format!("rh-pool-{}-{i}.gif", std::process::id()));
        gif(&p, (i * 40) as u8);
        // Each picture straddles tile edges at scale 1.
        html += &format!("<img src='file://{}' width=60 height=40 style='position:absolute;left:{}px;top:{}px'>", p.display(), 230 + 7 * i, 230 + 60 * i);
        files.push(p);
    }
    let mut page = engine.load_html(&html, Url::parse("file:///page.html").unwrap(), Viewport { width: 600.0, height: 600.0 });
    let _ = engine.tick(&mut page);
    rabbithole_engine::tiles::set_test_override(Some(true));
    let imgs: Vec<_> = page.images.values().filter(|i| i.is_animated()).cloned().collect();
    assert_eq!(imgs.len(), 6);
    // Owned copies: the page is ticked (mutably) between paints.
    let items = page.display_list.items.clone();
    let items = &items;
    let sticky: Vec<usize> = page.display_list.sticky.iter().map(|p| p.item).collect();
    let index = ItemIndex::build_items(items, &sticky);
    let fonts = page.fonts.clone();
    let view = TileView::new(1.0);
    let (w, h) = (600, 600);
    let jobs = grid(w, h);
    let src = TileSource { items, index: Some(&index), view, fast: None };
    let pool = RasterPool::new(4);
    let snap = engine.paint_snapshot(&page).expect("snapshot on");
    let paint = |pool: &RasterPool| {
        let (done, _) = raster_tiles(pool, &src, &fonts, &jobs);
        stitch(w, h, &done.iter().map(|d| (d.rect, d.pixels.clone().unwrap())).collect::<Vec<_>>())
    };
    let first = paint(&pool);
    // The animation clock moves on under the snapshot.
    let start: Vec<usize> = imgs.iter().map(|i| i.current_frame()).collect();
    let t0 = std::time::Instant::now();
    while imgs.iter().zip(&start).all(|(i, s)| i.current_frame() == *s) && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(15));
        let _ = engine.tick(&mut page);
    }
    assert!(imgs.iter().zip(&start).any(|(i, s)| i.current_frame() != *s), "the animation never advanced");
    for _ in 0..5 {
        assert!(paint(&pool).data == first.data, "tiles painted later under one snapshot differ");
    }
    // Sequential under the same snapshot agrees too.
    let seq = stitch(w, h, &jobs.iter().map(|j| (j.rect, std::sync::Arc::new(raster_tile_indexed(items, &index, j.rect, &view, &*fonts).data))).collect::<Vec<_>>());
    assert!(seq.data == first.data);
    drop(snap);
    assert!(paint(&pool).data != first.data, "without the snapshot the current frame shows");
    rabbithole_engine::tiles::set_test_override(None);
    for f in files {
        let _ = std::fs::remove_file(f);
    }
}

#[test]
fn a_layer_painted_with_a_shift_prepares_the_fonts_of_the_shifted_region() {
    // A scroller's grid is anchored far from where its items are: the tiles read the items `shift` before them.
    let mut engine = engine();
    let mut html = String::from("<html><body style=\"margin:0\">");
    for i in 0..30 {
        html.push_str(&format!("<p style=\"margin:0;height:30px\">row {i} with some text</p>"));
    }
    html.push_str("</body></html>");
    let page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 320.0, height: 400.0 });
    let items = &page.display_list.items;
    let index = ItemIndex::build(&page.display_list);
    let pool = RasterPool::new(2);
    for scale in [1.0f32, 2.625] {
        let shift = (0.0, 1040.0);
        let view = TileView { layer_shift: Some(shift), ..TileView::new(scale) };
        let jobs: Vec<TileJob> = grid((320.0 * scale) as u32, (400.0 * scale) as u32)
            .into_iter()
            .map(|j| TileJob { rect: TileRect::new(j.rect.x, j.rect.y + 1040, j.rect.w, j.rect.h), priority: j.priority })
            .collect();
        let src = TileSource { items, index: Some(&index), view, fast: None };
        let (done, report) = raster_tiles(&pool, &src, &page.fonts, &jobs);
        assert_eq!((report.misses, report.failed, report.redone_with_context), (0, 0, false), "scale {scale}: {report:?}");
        let inked = done.iter().filter(|d| d.pixels.as_ref().is_ok_and(|p| p.iter().any(|&px| px != 0))).count();
        assert!(inked > 0, "scale {scale}: the shifted tiles hold the text");
    }
}
