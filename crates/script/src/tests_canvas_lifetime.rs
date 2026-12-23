//! How long canvas pixels are held.
use crate::tests::{run, setup};
use crate::ScriptHost;

fn pixel_bytes(host: &ScriptHost) -> usize {
    crate::canvas2d::store(|st| st.surfaces.values().filter(|s| s.owner == host.serial).map(|s| s.rgba.len()).sum())
}

#[test]
fn a_dimension_change_drops_a_canvas_elements_pixels_at_once() {
    for change in [
        "c.width = 0; g.width = 0;",
        "c.height = 1; g.height = 1;",
        "c.setAttribute('width', '1'); g.setAttribute('height', '0');",
        "c.setAttributeNS(null, 'height', '0'); g.setAttributeNS(null, 'width', '1');",
    ] {
        let (mut env, mut host) = setup("<body></body>");
        run(&mut env, &mut host, "globalThis.c = document.createElement('canvas'); c.width = c.height = 1000; c.getContext('2d').fillRect(0, 0, 1, 1); globalThis.g = document.createElement('canvas'); g.width = g.height = 1000; g.getContext('webgl');");
        assert_eq!(pixel_bytes(&host), 8_000_000, "{change}");
        // (The canvases are not used again.)
        run(&mut env, &mut host, change);
        assert!(pixel_bytes(&host) <= 8_000, "{change}: {}", pixel_bytes(&host));
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }
}

/// Node wrappers are strong for the life of their document, so a detached
/// `<canvas>` nothing refers to keeps its surface: such canvases are left out
/// of the pixel budget.
#[test]
fn a_detached_canvas_keeps_its_surface_through_collection() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, "(() => { const c = document.createElement('canvas'); c.width = c.height = 100; c.getContext('2d'); })();");
    host.gc();
    run(&mut env, &mut host, "void 0;");
    assert_eq!(pixel_bytes(&host), 40_000);
}
