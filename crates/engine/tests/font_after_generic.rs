//! A web font named after a generic family (`Arial, sans-serif, "Icons"`)
//! serves the characters the generic's font lacks, and only those.
use rabbithole_engine::gfx::{font_ext::sfnt, Family, FontContext};
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MONO: &[u8] = include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf");
const VIEW: Viewport = Viewport { width: 500.0, height: 250.0 };
/// The bundled fonts have a glyph of their own for the first.
const ICON: char = '\u{F000}';
const OTHER_ICON: char = '\u{10FFFD}';

/// A font that draws `W` for `a` and both icons, and has nothing else.
fn icons() -> Vec<u8> {
    let bundled = FontContext::new();
    let glyph = bundled.shape(bundled.select(Family::Mono, 400, false), 20.0, "W", 0.0)[0].glyph as u32;
    let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 10, 0, 0, 0, 12];
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    for n in [16 + 3 * 12, 0, 3u32] {
        cmap.extend_from_slice(&n.to_be_bytes());
    }
    for c in ['a', ICON, OTHER_ICON] {
        for n in [c as u32, c as u32, glyph] {
            cmap.extend_from_slice(&n.to_be_bytes());
        }
    }
    let dir = sfnt::table_directory(MONO, 0).unwrap();
    let tables: Vec<_> = dir.iter().map(|t| {
        let bytes = if t.tag == *b"cmap" { cmap.as_slice() } else { &MONO[t.offset as usize..(t.offset + t.length) as usize] };
        (t.tag, bytes)
    }).collect();
    sfnt::build_sfnt(0x00010000, &tables)
}

fn serve() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let paths = Arc::new(Mutex::new(Vec::new()));
    let (seen, font) = (paths.clone(), icons());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut lines = BufReader::new(&mut stream).lines();
            let Some(Ok(first)) = lines.next() else { continue };
            for line in lines {
                if line.map_or(true, |s| s.is_empty()) {
                    break;
                }
            }
            let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
            // (The page's icon is asked for whenever it suits the engine.)
            if path != "/favicon.ico" {
                seen.lock().unwrap().push(path);
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: font/ttf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", font.len());
            let _ = stream.write_all(&font);
        }
    });
    (origin, paths)
}

const STYLE: &str = "@font-face { font-family: Icons; src: url(icons.ttf) } span, i { font: 20px 'No Such Font', sans-serif; white-space: pre }
    .after { font-family: 'No Such Font', sans-serif, 'Icons' } .first { font-family: Icons, sans-serif } .alone { font-family: Icons }";

fn open(origin: &str, body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let html = format!("<!doctype html><style>{STYLE}</style>{body}<script>const w = (id) => document.getElementById(id).getBoundingClientRect().width.toFixed(2);</script>");
    let mut page = engine.load_html(&html, Url::parse_absolute(&format!("{origin}/page.html")).unwrap(), VIEW);
    engine.settle_for_snapshot(&mut page, Duration::from_millis(200));
    (engine, page)
}

fn until(engine: &Engine, page: &mut Page, condition: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while !engine.eval_in_page(page, &format!("String({condition})")).contains("true") {
        assert!(Instant::now() < end, "timed out: {condition}");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn it_draws_what_the_generic_lacks_and_no_ordinary_text() {
    let (origin, seen) = serve();
    for icon in [ICON, OTHER_ICON] {
        let (engine, mut page) = open(&origin, &format!(
            "<span id=icon class=after>{icon}</span><br><span id=alone class=alone>{icon}</span><br><span id=first class=first>{icon}</span><br>\
             <span id=text class=after>banana</span><br><span id=plain>banana</span><br><span id=both class=after>banana{icon}</span><br>\
             <span id=named class=first>a</span><br><span id=named2 class=alone>a</span>"));
        until(&engine, &mut page, "w('icon') === w('alone')");
        until(&engine, &mut page, "w('icon') === w('first') && w('text') === w('plain') && w('named') === w('named2')
            && Math.abs(w('both') - w('plain') - w('icon')) < 0.05");
        assert!(!engine.eval_in_page(&mut page, "w('icon')").contains("0.00"));
        engine.check_incremental(&mut page).unwrap();
    }
    assert!(seen.lock().unwrap().iter().all(|p| p == "/icons.ttf"));
}

#[test]
fn after_system_ui_it_serves_private_use_characters_only() {
    let style = "<style>.ui { font-family: system-ui, Icons }</style>";
    let (origin, seen) = serve();
    let (engine, mut page) = open(&origin, &format!("{style}<span id=han class=ui>\u{76F4}</span>"));
    engine.settle_for_snapshot(&mut page, Duration::from_millis(100));
    assert!(seen.lock().unwrap().is_empty());
    let (engine, mut page) = open(&origin, &format!("{style}<span id=icon class=ui>{ICON}</span><br><span id=alone class=alone>{ICON}</span>"));
    until(&engine, &mut page, "w('icon') === w('alone')");
}

#[test]
fn it_is_asked_for_when_such_a_character_appears() {
    for add in [
        format!("const i = document.createElement('i'); i.className = 'after'; i.id = 'new'; i.textContent = '{ICON}'; document.body.append(i);"),
        format!("document.head.insertAdjacentHTML('beforeend', '<style>#new::before {{ content: \"{ICON}\" }}</style>');"),
        format!("document.getElementById('new').textContent = '{ICON}';"),
        format!("document.getElementById('new').firstChild.data = '{ICON}';"),
    ] {
        let (origin, seen) = serve();
        let new = if add.contains("createElement") { "" } else { "<i class=after id=new>b</i>" };
        let (engine, mut page) = open(&origin, &format!("<span id=text class=after>Ordinary text, “quotes” — Ελλάδα</span>{new}"));
        engine.eval_in_page(&mut page, "document.getElementById('text').style.color = 'red'; w('text')");
        engine.settle_for_snapshot(&mut page, Duration::from_millis(100));
        assert!(seen.lock().unwrap().is_empty(), "{add}");
        let b = if add.contains("::before") { "b" } else { "" };
        engine.eval_in_page(&mut page, &format!("{add} document.body.insertAdjacentHTML('beforeend', '<br><span class=probe id=want>{b}</span>'); 0"));
        // (12.04 px: the advance of the monospaced glyph at 20 px.)
        until(&engine, &mut page, "Math.abs(w('new') - w('want') - 12.04) < 0.05");
        assert_eq!(*seen.lock().unwrap(), ["/icons.ttf"], "{add}");
    }
}
