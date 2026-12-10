//! `preload_system_fonts` runs once per process and makes every later system
//! font load come from the files it opened. This is its own test binary because the
//! preloaded set is process-wide.

use rabbithole_gfx::{preload_system_fonts, Family, FontContext};

#[test]
fn preloaded_system_fonts_serve_every_face_without_the_disk() {
    let (faces, files) = preload_system_fonts();
    assert_eq!(preload_system_fonts(), (0, 0), "a second call does nothing");
    let fonts = FontContext::new();
    let before = fonts.face_count();
    let found = fonts.load_system_fonts();
    if std::path::Path::new("/usr/share/fonts").exists() || std::path::Path::new("/System/Library/Fonts").exists() {
        assert!(found >= 1 && faces >= 1 && files >= 1, "expected system fonts on this machine: found {found}, preloaded {faces} faces in {files} files");
        assert!(fonts.face_count() > before);
    }
    // Shaping and fallback still work (a face outside the preloaded set is
    // unavailable and falls back to the bundled fonts).
    let sans = fonts.select(Family::Sans, 400, false);
    let _ = fonts.fallback_for_char('中', sans);
    assert_eq!(fonts.shape(sans, 16.0, "a中b", 0.0).len(), 3);
    assert!(fonts.measure(sans, 16.0, "Hello") > 20.0);
}
