//! "Add to home screen" (Android): the page's web app manifest and icons are
//! turned into a launcher shortcut that opens the page's start URL in
//! RabbitHole.
//!
//! The content thread reads the `<link>` elements of the document
//! ([`scan_page`]); a worker thread then fetches the manifest and the best
//! icon and decodes it ([`build`]); the UI thread hands the label, URL and
//! ARGB pixels to `MainActivity.pinShortcut`. The pure parts (manifest
//! parsing, icon choice, scaling, the generated letter icon) are tested on
//! every platform.

use rabbithole_engine::dom::Document;
use rabbithole_engine::gfx::Image;
use rabbithole_engine::net::{site_of, CredentialsMode, Destination, Fetcher, Initiator, Request, Url};
use rabbithole_engine::Page;

/// Edge of the icon handed to the launcher.
pub const ICON_SIZE: u32 = 192;
/// Icons larger than this (in bytes) are not fetched.
const MAX_ICON_BYTES: usize = 4 << 20;

/// An icon the page offers.
#[derive(Debug, Clone, PartialEq)]
pub struct IconCandidate {
    pub url: Url,
    /// Width in pixels from `sizes`, when given.
    pub size: Option<u32>,
}

/// What the document says about itself.
#[derive(Debug, Clone)]
pub struct PageLinks {
    pub page: Url,
    pub title: String,
    pub manifest: Option<Url>,
    /// `<link rel=icon>` and `rel=apple-touch-icon`.
    pub icons: Vec<IconCandidate>,
}

/// RGBA pixels packed as ARGB ints, as `Bitmap.createBitmap(int[], ...)` wants.
#[derive(Debug, Clone)]
pub struct IconPixels {
    pub w: u32,
    pub h: u32,
    pub argb: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct Shortcut {
    pub id: String,
    pub label: String,
    pub url: String,
    pub icon: IconPixels,
}

/// Parse a `sizes` attribute/member (`"48x48 192x192"`) into widths.
fn parse_sizes(s: &str) -> Vec<u32> {
    s.split_ascii_whitespace().filter_map(|d| d.split(['x', 'X']).next().and_then(|w| w.parse().ok())).collect()
}

/// Read the manifest link, the icon links and the title from the document.
pub fn scan_page(page: &Page) -> PageLinks {
    let doc: &Document = &page.doc;
    let mut manifest = None;
    let mut icons = Vec::new();
    for n in doc.descendants(Document::ROOT) {
        let Some(el) = doc.element(n) else { continue };
        if el.tag != "link" {
            continue;
        }
        let rel = el.attr("rel").unwrap_or("").to_ascii_lowercase();
        let Some(href) = el.attr("href").map(str::trim).filter(|h| !h.is_empty()) else { continue };
        let Some(url) = page.base_url.join(href) else { continue };
        let rels: Vec<&str> = rel.split_ascii_whitespace().collect();
        if rels.contains(&"manifest") && manifest.is_none() {
            manifest = Some(url);
        } else if rels.contains(&"icon") || rels.contains(&"apple-touch-icon") || rels.contains(&"apple-touch-icon-precomposed") {
            let size = el.attr("sizes").and_then(|s| parse_sizes(s).into_iter().max());
            icons.push(IconCandidate { url, size });
        }
    }
    PageLinks { page: page.url.clone(), title: page.title.clone(), manifest, icons }
}

/// What a manifest contributes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManifestInfo {
    pub name: Option<String>,
    pub start_url: Option<Url>,
    pub icons: Vec<IconCandidate>,
}

fn non_empty(v: Option<&serde_json::Value>) -> Option<String> {
    v.and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Parse a web app manifest; relative URLs resolve against `manifest_url`.
/// Label preference: `short_name`, then `name`.
pub fn parse_manifest(text: &str, manifest_url: &Url) -> ManifestInfo {
    let text = text.trim_start_matches('\u{feff}');
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return ManifestInfo::default() };
    let name = non_empty(v.get("short_name")).or_else(|| non_empty(v.get("name")));
    let start_url = non_empty(v.get("start_url")).and_then(|s| manifest_url.join(&s)).filter(|u| u.is_http());
    let mut icons = Vec::new();
    if let Some(list) = v.get("icons").and_then(|i| i.as_array()) {
        for icon in list {
            let Some(src) = non_empty(icon.get("src")) else { continue };
            let Some(url) = manifest_url.join(&src) else { continue };
            let ty = non_empty(icon.get("type")).unwrap_or_default();
            if ty.contains("svg") || url.path.to_ascii_lowercase().ends_with(".svg") {
                continue; // cannot be decoded
            }
            let size = non_empty(icon.get("sizes")).and_then(|s| parse_sizes(&s).into_iter().max());
            icons.push(IconCandidate { url, size });
        }
    }
    ManifestInfo { name, start_url, icons }
}

/// Order candidates by closeness to the target size (unknown sizes last,
/// larger-than-target preferred over smaller).
pub fn rank_icons(mut icons: Vec<IconCandidate>) -> Vec<IconCandidate> {
    let score = |i: &IconCandidate| match i.size {
        Some(s) if s >= ICON_SIZE => (s - ICON_SIZE) as i64,
        Some(s) => (ICON_SIZE - s) as i64 * 3,
        None => 10_000,
    };
    icons.sort_by_key(score);
    icons
}

/// Scale to fit `ICON_SIZE` x `ICON_SIZE` (area average, never enlarged
/// beyond 2x), centred on a transparent square, as ARGB ints.
pub fn to_icon_pixels(img: &Image) -> IconPixels {
    let (sw, sh) = (img.width.max(1), img.height.max(1));
    let scale = (ICON_SIZE as f32 / sw.max(sh) as f32).min(2.0);
    let dw = ((sw as f32 * scale).round() as u32).clamp(1, ICON_SIZE);
    let dh = ((sh as f32 * scale).round() as u32).clamp(1, ICON_SIZE);
    let (ox, oy) = ((ICON_SIZE - dw) / 2, (ICON_SIZE - dh) / 2);
    let mut argb = vec![0i32; (ICON_SIZE * ICON_SIZE) as usize];
    for y in 0..dh {
        let (y0, y1) = (y * sh / dh, (((y + 1) * sh).div_ceil(dh)).min(sh).max(y * sh / dh + 1));
        for x in 0..dw {
            let (x0, x1) = (x * sw / dw, (((x + 1) * sw).div_ceil(dw)).min(sw).max(x * sw / dw + 1));
            let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = ((sy * sw + sx) * 4) as usize;
                    let Some(p) = img.rgba.get(i..i + 4) else { continue };
                    // Weight colour by alpha so transparent pixels do not darken edges.
                    let al = p[3] as u32;
                    r += p[0] as u32 * al;
                    g += p[1] as u32 * al;
                    b += p[2] as u32 * al;
                    a += al;
                    n += 1;
                }
            }
            if n == 0 || a == 0 {
                continue;
            }
            let (r, g, b, a) = (r / a, g / a, b / a, a / n);
            argb[((oy + y) * ICON_SIZE + ox + x) as usize] = ((a << 24) | (r << 16) | (g << 8) | b) as i32;
        }
    }
    IconPixels { w: ICON_SIZE, h: ICON_SIZE, argb }
}

/// 5x7 glyph rows (bit 4 = leftmost column) for 0-9 and A-Z.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 2, 4, 8, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 30, 1, 1, 17, 14],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 2, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 17, 25, 21, 19, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 27, 17],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        _ => [0, 0, 0, 0, 0, 0, 0],
    }
}

/// A coloured square with the first letter of `label` (the colour follows
/// the text, so the same site always gets the same icon).
pub fn letter_icon(label: &str) -> IconPixels {
    let letter = label.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_ascii_uppercase()).unwrap_or('?');
    let hash = label.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    let palette: [u32; 6] = [0x2f6fed, 0x1f9d6b, 0xd9622b, 0x8a4fd1, 0xc2364f, 0x37808f];
    let bg = 0xff00_0000 | palette[(hash % 6) as usize];
    let mut argb = vec![bg as i32; (ICON_SIZE * ICON_SIZE) as usize];
    let cell = 16u32; // 5 columns x 7 rows at 16 px: 80 x 112
    let (gx, gy) = ((ICON_SIZE - 5 * cell) / 2, (ICON_SIZE - 7 * cell) / 2);
    let rows = glyph(letter);
    for (ry, bits) in rows.iter().enumerate() {
        for rx in 0..5u32 {
            if bits & (1 << (4 - rx)) != 0 {
                for dy in 0..cell {
                    for dx in 0..cell {
                        argb[((gy + ry as u32 * cell + dy) * ICON_SIZE + gx + rx * cell + dx) as usize] = 0xffff_ffffu32 as i32;
                    }
                }
            }
        }
    }
    IconPixels { w: ICON_SIZE, h: ICON_SIZE, argb }
}

/// Stable shortcut id for a URL (same page, same shortcut).
pub fn shortcut_id(url: &str) -> String {
    let h = url.bytes().fold(14695981039346656037u64, |h, b| (h ^ b as u64).wrapping_mul(1099511628211));
    format!("rh-{h:016x}")
}

/// A request the page makes, not the user.
fn page_request(page: &Url, url: &Url, dest: Destination) -> Request {
    Request::get(url.clone()).from_client(Initiator::of(page)).with_dest(dest)
}

/// The manifest, without credentials.
fn fetch_text(f: &Fetcher, page: &Url, url: &Url) -> Option<String> {
    let mut request = page_request(page, url, Destination::Empty);
    request.credentials = CredentialsMode::Omit;
    let r = f.request(&request).ok().filter(|r| r.status == 200 && r.body.len() <= (1 << 20))?;
    String::from_utf8(r.body).ok()
}

fn fetch_icon(f: &Fetcher, page: &Url, c: &IconCandidate) -> Option<IconPixels> {
    let r = f.request(&page_request(page, &c.url, Destination::Image)).ok().filter(|r| r.status == 200 && r.body.len() <= MAX_ICON_BYTES)?;
    let img = Image::decode(&r.body)?;
    Some(to_icon_pixels(&img))
}

/// Fetch the manifest and the best icon (blocking: call from a worker
/// thread). Falls back to the page's own icons, then to a letter icon.
pub fn build(fetcher: &Fetcher, links: &PageLinks) -> Shortcut {
    // The page chose these URLs.
    let mut fetcher = fetcher.clone();
    if links.page.scheme != "file" {
        fetcher.local_files = rabbithole_engine::net::LocalFiles::Refused;
    }
    let fetcher = &fetcher;
    let manifest = links.manifest.as_ref().and_then(|u| fetch_text(fetcher, &links.page, u).map(|t| parse_manifest(&t, u))).unwrap_or_default();
    let host = links.page.host.clone();
    let label = manifest
        .name
        .clone()
        .or_else(|| Some(links.title.trim().to_string()).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| host.trim_start_matches("www.").to_string());
    let label: String = label.chars().take(40).collect();
    // The start URL must stay on the page's site.
    let url = manifest.start_url.filter(|u| site_of(&u.host) == site_of(&links.page.host)).unwrap_or_else(|| links.page.clone());
    let mut candidates = rank_icons(manifest.icons);
    candidates.extend(rank_icons(links.icons.clone()));
    let icon = candidates.iter().take(5).find_map(|c| fetch_icon(fetcher, &links.page, c)).unwrap_or_else(|| letter_icon(&label));
    let url = url.to_string();
    Shortcut { id: shortcut_id(&url), label, url, icon }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn the_manifest_and_icon_are_requests_of_the_page() {
        use std::io::{Read, Write};
        use rabbithole_engine::net::CookieJar;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut head = [0u8; 4096];
                let n = stream.read(&mut head).unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..n]).to_ascii_lowercase();
                log.lock().unwrap().push((head.split_whitespace().nth(1).unwrap_or_default().to_string(), head.contains("cookie:")));
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let at = |path: &str| u(&format!("http://127.0.0.1:{port}{path}"));
        let jar = std::sync::Arc::new(std::sync::Mutex::new(CookieJar::new()));
        jar.lock().unwrap().store_from_headers(&at("/"), &["s=1; SameSite=Strict; Path=/".into()]);
        let mut fetcher = Fetcher::isolated();
        fetcher.cookies = Some(jar);
        for (page, icon_path, cookie) in [(format!("http://localhost:{port}/"), "/cross.png", false), (format!("http://127.0.0.1:{port}/"), "/own.png", true)] {
            let links = PageLinks { page: u(&page), title: "T".into(), manifest: Some(at("/m.json")), icons: vec![IconCandidate { url: at(icon_path), size: None }] };
            seen.lock().unwrap().clear();
            build(&fetcher, &links);
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen.iter().find(|s| s.0 == icon_path).map(|s| s.1), Some(cookie), "{page}: {seen:?}");
            assert_eq!(seen.iter().find(|s| s.0 == "/m.json").map(|s| s.1), Some(false), "a manifest goes without credentials: {seen:?}");
        }
    }

    #[test]
    fn a_web_page_names_no_local_manifest() {
        let dir = std::env::temp_dir().join(format!("rh-shortcut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.json"), r#"{"name":"SECRET"}"#).unwrap();
        let path = dir.join("m.json").to_string_lossy().replace('\\', "/");
        let manifest = Some(u(&format!("file:///{}", path.trim_start_matches('/'))));
        let label = |page: &str| {
            let links = PageLinks { page: u(page), title: "Title".into(), manifest: manifest.clone(), icons: Vec::new() };
            build(&Fetcher::isolated(), &links).label
        };
        let (web, local) = (label("http://example.test/"), label("file:///page.html"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(web, "Title");
        assert_eq!(local, "SECRET");
    }

    #[test]
    fn manifest_fields_and_icon_choice() {
        let m = parse_manifest(
            r#"{"name":"Long Name","short_name":"Short","start_url":"/app/?x=1",
               "icons":[{"src":"i48.png","sizes":"48x48"},{"src":"/i512.png","sizes":"512x512","type":"image/png"},
                        {"src":"i192.png","sizes":"192x192"},{"src":"logo.svg","sizes":"any","type":"image/svg+xml"}]}"#,
            &u("https://example.com/static/site.webmanifest"),
        );
        assert_eq!(m.name.as_deref(), Some("Short"));
        assert_eq!(m.start_url.unwrap().to_string(), "https://example.com/app/?x=1");
        assert_eq!(m.icons.len(), 3, "svg skipped");
        let ranked = rank_icons(m.icons);
        assert_eq!(ranked[0].url.to_string(), "https://example.com/static/i192.png");
        assert_eq!(ranked[1].size, Some(512));
        assert_eq!(ranked[2].size, Some(48));
        assert_eq!(parse_manifest("not json", &u("https://example.com/m")), ManifestInfo::default());
        let n = parse_manifest("\u{feff}{\"name\":\"Only\"}", &u("https://example.com/m"));
        assert_eq!(n.name.as_deref(), Some("Only"));
    }

    #[test]
    fn scaling_and_letter_icon() {
        let img = Image::new(2, 2, vec![255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255]);
        let p = to_icon_pixels(&img);
        assert_eq!((p.w, p.h, p.argb.len()), (192, 192, 192 * 192));
        // 2x2 is enlarged at most 2x: a 4x4 red square in the middle.
        assert_eq!(p.argb[(96 * 192 + 96) as usize] as u32, 0xffff0000);
        assert_eq!(p.argb[0], 0);
        let l = letter_icon("Example");
        assert_eq!(l.argb.len(), 192 * 192);
        assert!(l.argb.iter().any(|&c| c as u32 == 0xffff_ffff));
        assert_eq!(letter_icon("Example").argb, l.argb);
        assert!(shortcut_id("https://a/").starts_with("rh-"));
    }
}
