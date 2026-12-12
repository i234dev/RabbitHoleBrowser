//! `install_system_font_catalog` replaces the scan and the file access of a
//! process that cannot open paths. This is its own test binary because the
//! catalog is process-wide.

#![cfg(unix)]

use rabbithole_gfx::font_ext::sysfonts::{scan_system_fonts, SystemFace};
use rabbithole_gfx::{install_system_font_catalog, Family, FontContext};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[test]
fn an_installed_catalog_serves_every_face_through_its_opener() {
    // Prime the process scan before replacing it. The first host family can
    // also be bundled, in which case selecting it can bypass the opener.
    let _ = scan_system_fonts();
    let family = String::from("Catalog Test Sans");
    let faces: Vec<SystemFace> = [(400, "Regular"), (700, "Bold")]
        .into_iter()
        .map(|(weight, style)| SystemFace {
            path: PathBuf::from(format!("opaque:{weight}")),
            index: 0,
            family: family.clone(),
            full_name: format!("{family} {style}"),
            weight,
            italic: false,
        })
        .collect();
    let opened = Arc::new(Mutex::new(Vec::new()));
    let requests = opened.clone();
    let opener = move |path: &std::path::Path| {
        let file = match path.to_str()? {
            "opaque:400" => "DejaVuSans.ttf",
            "opaque:700" => "DejaVuSans-Bold.ttf",
            _ => return None,
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let font = std::fs::File::open(dir.join(file)).unwrap();
        requests.lock().unwrap().push(path.to_path_buf());
        Some(Arc::new(font))
    };
    assert!(install_system_font_catalog(faces.clone(), Box::new(opener)));
    assert!(!install_system_font_catalog(Vec::new(), Box::new(|_| None)), "a second install changes nothing");

    let fonts = FontContext::new();
    let found = fonts.load_system_fonts();
    assert_eq!(found, faces.len(), "the catalog is what the context registers");
    assert!(opened.lock().unwrap().is_empty(), "registration is lazy");
    for face in &faces {
        let id = fonts.select_family(std::slice::from_ref(&face.family), Family::Sans, face.weight, face.italic);
        assert_eq!(fonts.face_name(id), face.full_name);
        assert!(fonts.is_face_available(id));
        assert!(fonts.measure(id, 16.0, "Hello") > 20.0);
        assert!(opened.lock().unwrap().contains(&face.path), "missing request for {:?}", face.path);
    }
}
