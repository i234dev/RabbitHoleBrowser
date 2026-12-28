//! A top-level `application/xml` or `text/xml` response whose root is an
//! XHTML-namespace `html` element is an XHTML document (HTML "Loading XML
//! documents"); other XML stays shown as source text.

use rabbithole_engine::net::{Response, Url};
use rabbithole_engine::{Engine, Page, Viewport};

const VIEW: Viewport = Viewport { width: 800.0, height: 600.0 };

fn load(content_type: &str, body: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let response = Response {
        from: None,
        url: Url::parse("https://example.test/a.xml").unwrap(),
        opaque: false,
        status: 200,
        content_type: content_type.into(),
        charset: Some("utf-8".into()),
        body: body.as_bytes().to_vec(),
        headers: Vec::new(),
        status_text: None,
    };
    let loaded = e.loader.load_response(response, VIEW);
    let page = e.build_page(loaded, VIEW);
    (e, page)
}

const XHTML: &str = r#"<?xml version="1.0"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>t</title>
<style type="text/css"><![CDATA[#foo { background-color : lime }]]></style></head>
<body><p id="foo">x</p></body></html>"#;

#[test]
fn application_xml_with_xhtml_root_is_an_xhtml_document() {
    let (e, mut page) = load("application/xml", XHTML);
    let out = e.eval_in_page(&mut page, "getComputedStyle(document.getElementById('foo')).backgroundColor");
    assert!(out.contains("rgb(0, 255, 0)"), "{out}");
    let out = e.eval_in_page(&mut page, "document.contentType");
    assert!(out.contains("application/xml"), "{out}");
}

#[test]
fn text_xml_with_xhtml_root_is_an_xhtml_document() {
    let (e, mut page) = load("text/xml", XHTML);
    let out = e.eval_in_page(&mut page, "getComputedStyle(document.getElementById('foo')).backgroundColor");
    assert!(out.contains("rgb(0, 255, 0)"), "{out}");
}

#[test]
fn other_xml_is_still_shown_as_text() {
    let (e, mut page) = load("application/xml", "<?xml version=\"1.0\"?><feed><title>t</title></feed>");
    let out = e.eval_in_page(&mut page, "document.querySelector('pre') ? 'pre' : 'none'");
    assert!(out.contains("pre"), "{out}");
}
