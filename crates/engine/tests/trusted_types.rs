use rabbithole_engine::{net::Url, Engine, Viewport};

#[test]
fn svg_script_text_is_checked_when_connected() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.loader.load_images = false;
    let mut page = engine.load_html(
        r#"<!doctype html>
        <meta http-equiv="Content-Security-Policy" content="require-trusted-types-for 'script'">
        <body><script>
        const namespace = "http://www.w3.org/2000/svg";
        const source = "globalThis.svgRan = true;";
        const svg = document.createElementNS(namespace, "svg");
        document.body.appendChild(svg);

        globalThis.svgRan = false;
        const blocked = document.createElementNS(namespace, "script");
        blocked.textContent = source;
        globalThis.svgTextWasSet = blocked.textContent === source;
        svg.appendChild(blocked);
        globalThis.svgWasBlocked = !svgRan;

        trustedTypes.createPolicy("default", {
            createScript(text, type, sink) {
                if (text === source && type === "TrustedScript" && sink === "SVGScriptElement text") {
                    return "globalThis.svgRan = 'approved';";
                }
                return null;
            }
        });
        const allowed = document.createElementNS(namespace, "script");
        allowed.textContent = source;
        svg.appendChild(allowed);
        </script>"#,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 600., height: 400. },
    );
    assert_eq!(engine.eval_in_page(&mut page, "svgTextWasSet"), "true");
    assert_eq!(engine.eval_in_page(&mut page, "svgWasBlocked"), "true");
    assert_eq!(engine.eval_in_page(&mut page, "svgRan"), "'approved'");
}
