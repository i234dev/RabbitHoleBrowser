//! `contain-intrinsic-size: auto` remembers the last rendered size.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

#[test]
fn contained_auto_box_uses_the_size_of_the_last_rendering_opportunity() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(
        "<!doctype html><style>body{margin:0} #d{display:inline-block;width:100px;height:50px;contain-intrinsic-size:auto 10px auto 20px}</style><div id=d></div><script>0</script>",
        Url::parse("https://example.test/remembered").unwrap(),
        Viewport { width: 800., height: 600. },
    );
    engine.tick(&mut page);
    let size = |engine: &Engine, page: &mut rabbithole_engine::Page| {
        engine.eval_in_page(page, "const d=document.getElementById('d');d.style.contentVisibility='hidden';d.style.width='auto';d.style.height='auto';[d.offsetWidth,d.offsetHeight].join('x')")
            .trim_matches(|c| c == '\'' || c == '"').to_string()
    };
    assert_eq!(size(&engine, &mut page), "100x50");
}
