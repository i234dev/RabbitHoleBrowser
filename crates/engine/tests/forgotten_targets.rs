//! An event target that only its own listener names still gets the event that
//! is on its way: the work behind it keeps it, not the listener.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

/// What makes the target `t`, the event, and what the page does once the target is forgotten.
const KINDS: &[(&str, &str, &str, &str)] = &[
    ("idb open", "const t = indexedDB.open('a');", "success", ""),
    ("idb upgrade", "const t = indexedDB.open('b', 3);", "upgradeneeded", ""),
    ("idb delete", "const t = indexedDB.deleteDatabase('c');", "success", ""),
    ("idb transaction", "const r = indexedDB.open('d'); r.onupgradeneeded = () => r.result.createObjectStore('s'); await new Promise(ok => { r.onsuccess = ok; }); const t = r.result.transaction('s', 'readwrite'); t.objectStore('s').put(1, 1);", "complete", ""),
    ("idb request", "const r = indexedDB.open('e'); r.onupgradeneeded = () => r.result.createObjectStore('s'); await new Promise(ok => { r.onsuccess = ok; }); const t = r.result.transaction('s', 'readwrite').objectStore('s').put(1, 1);", "success", ""),
    ("idb version change", "const r = indexedDB.open('f', 1); await new Promise(ok => { r.onsuccess = ok; }); const t = r.result; t.addEventListener('versionchange', () => t.close());", "versionchange", "indexedDB.open('f', 2)"),
    ("oscillator", "const c = new AudioContext(), t = c.createOscillator(); t.connect(c.destination); t.start(); t.stop(c.currentTime + 0.02);", "ended", ""),
    ("offline audio", "const t = new OfflineAudioContext(1, 128, 44100); t.startRendering();", "complete", ""),
    ("media source", "const t = new MediaSource(), v = document.createElement('video'); v.src = URL.createObjectURL(t);", "sourceopen", ""),
    ("any signal", "const t = AbortSignal.any([control.signal]);", "abort", "control.abort()"),
    ("signal", "const t = control2.signal;", "abort", "control2.abort()"),
    ("animation", "const t = document.body.animate([{ opacity: 0 }, { opacity: 1 }], 30);", "finish", ""),
    ("channel", "const a = new RTCPeerConnection(), b = new RTCPeerConnection(); a.onicecandidate = e => e.candidate && b.addIceCandidate(e.candidate); b.onicecandidate = e => e.candidate && a.addIceCandidate(e.candidate); const t = a.createDataChannel('c'); (async () => { await a.setLocalDescription(); await b.setRemoteDescription(a.localDescription); await b.setLocalDescription(); await a.setRemoteDescription(b.localDescription); })();", "open", ""),
    ("connection", "const t = new RTCPeerConnection(); t.createDataChannel('c'); t.setLocalDescription();", "icegatheringstatechange", ""),
];

#[test]
fn forgotten_targets_get_their_events() {
    let dir = std::env::temp_dir().join(format!("rh-forgotten-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.set_indexed_db_storage_path(dir.clone()).unwrap();
    let mut lost = Vec::new();
    for (way, listen) in [("listener", "t.addEventListener(type, () => { got = t instanceof EventTarget; })"), ("handler", "t['on' + type] = () => { got = t instanceof EventTarget; }")] {
        for &(name, make, event, after) in KINDS {
            let mut page = engine.load_html("<!doctype html><body>x</body>", Url::parse("http://127.0.0.1:8765/").unwrap(), Viewport { width: 800.0, height: 600.0 });
            engine.tick(&mut page);
            let made = engine.eval_in_page(&mut page, &format!("var got = '', failed = '', ready = false, type = '{event}', control = new AbortController(), control2 = new AbortController(); (async () => {{ {make} {listen}; }})().then(() => {{ ready = true; }}, e => {{ failed = String(e); }}); 0"));
            assert_eq!(made, "0", "{name}");
            let end = Instant::now() + Duration::from_secs(6);
            let mut told = false;
            loop {
                engine.tick(&mut page);
                page.collect_garbage();
                if !told && engine.eval_in_page(&mut page, "ready") == "true" {
                    told = true;
                    page.collect_garbage();
                    engine.eval_in_page(&mut page, after);
                }
                let got = engine.eval_in_page(&mut page, "got + failed");
                if got != "''" || Instant::now() > end {
                    println!("{way} {name}: {got}");
                    if got != "'true'" { lost.push(format!("{way} {name}: {got}")); }
                    break;
                }
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(lost.is_empty(), "{lost:#?}");
}
