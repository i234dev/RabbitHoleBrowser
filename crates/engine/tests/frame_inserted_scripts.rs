//! Scripts a parent inserts into a same-origin frame's document run in
//! the frame's realm, and the initial about:blank document of a frame in a
//! secure page is a secure context.
use rabbithole_engine::{net::Url, Engine, Viewport};

#[test]
fn script_inserted_into_frame_document_runs_in_the_frame() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let mut page = engine.load_html(
        r#"<!doctype html><body><script>
        const child = document.createElement("iframe");
        document.body.appendChild(child);
        const script = document.createElement("script");
        script.textContent = "document.title = 'ran ' + (window !== top) + ' ' + isSecureContext + ' ' + typeof crypto.subtle;";
        child.contentDocument.body.appendChild(script);
        window.seen = child.contentDocument.title;
        </script>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 600., height: 400. },
    );
    assert_eq!(engine.eval_in_page(&mut page, "seen"), "'ran true true object'");
}
