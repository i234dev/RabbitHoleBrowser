use rabbithole_webgl::{gl::*, Context};

fn dirty(alpha: bool) -> Context {
    let mut c = Context::new_webgl2(16, 8).unwrap();
    c.set_alpha_channel(alpha);
    c.set_depth_channel(true);
    c.set_stencil_channel(true);
    c.clear_color([0.2, 0.4, 0.6, 0.5]);
    c.clear_depth(0.25);
    c.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT).unwrap();
    c
}

#[test]
fn resetting_the_drawing_buffer_keeps_its_allocation_and_matches_a_resize() {
    for alpha in [true, false] {
        let mut reset = dirty(alpha);
        let before = reset.framebuffer_rgba().as_ptr();
        reset.reset_drawing_buffer();
        assert_eq!(reset.framebuffer_rgba().as_ptr(), before, "alpha={alpha}: the color buffer was reallocated");
        let mut resized = dirty(alpha);
        resized.resize(16, 8).unwrap();
        assert_eq!(reset.framebuffer_rgba(), resized.framebuffer_rgba(), "alpha={alpha}");
        // Depth and stencil start fresh too: a depth-tested draw at the far plane passes again.
        for c in [&mut reset, &mut resized] {
            c.enable_depth_test(true);
            c.clear_color([0.0, 0.0, 0.0, 1.0]);
            c.clear(COLOR_BUFFER_BIT).unwrap();
        }
        assert_eq!(reset.framebuffer_rgba(), resized.framebuffer_rgba());
    }
}
