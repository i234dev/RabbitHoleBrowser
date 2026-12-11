//! `install_system_font_catalog` replaces the scan and the file access of a
//! process that cannot open paths. This is its own test binary because the
//! catalog is process-wide.

#![cfg(unix)]

use rabbithole_gfx::font_ext::sysfonts::{scan_system_fonts, SystemFace};
use rabbithole_gfx::{install_system_font_catalog, Family, FontContext};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[test]
fn an_installed_catalog_serves_every_face_through_its_opener() {
    // The real scan, before the catalog exists, renamed to opaque paths.
    let real = scan_system_fonts();
    if real.is_empty() {
        return;
    }
    let mut files: Vec<PathBuf> = Vec::new();
    let faces: Vec<SystemFace> = real
        .iter()
        .map(|f| {
            let at = files.iter().position(|p| *p == f.path).unwrap_or_else(|| {
                files.push(f.path.clone());
                files.len() - 1
            });
            SystemFace { path: PathBuf::from(format!("opaque:{at}")), ..f.clone() }
        })
        .collect();
    let opened = Arc::new(AtomicUsize::new(0));
    let counter = opened.clone();
    let opener = move |path: &std::path::Path| {
        let at: usize = path.to_str()?.strip_prefix("opaque:")?.parse().ok()?;
        counter.fetch_add(1, Ordering::Relaxed);
        std::fs::File::open(files.get(at)?).ok().map(Arc::new)
    };
    assert!(install_system_font_catalog(faces.clone(), Box::new(opener)));
    assert!(!install_system_font_catalog(faces, Box::new(|_| None)), "a second install changes nothing");

    let fonts = FontContext::new();
    let found = fonts.load_system_fonts();
    assert_eq!(found, real.len(), "the catalog is what the context registers");
    let family = &real[0].family;
    let id = fonts.select_family(&[family.clone()], Family::Sans, real[0].weight, real[0].italic);
    assert!(fonts.is_face_available(id));
    assert!(fonts.measure(id, 16.0, "Hello") > 20.0);
    assert!(opened.load(Ordering::Relaxed) >= 1, "its data came through the opener");
}
