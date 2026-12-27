//! Small form state: indeterminate boxes, `<output>`, type changes, text areas.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

#[test]
fn form_state_matches_the_standard() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page = engine.load_html(
        "<!doctype html><body style='margin:0'><input type=checkbox id=c style='position:absolute;left:0;top:0;margin:0;width:20px;height:20px'>\
         <form id=f style='position:absolute;left:0;top:30px;margin:0'><output id=o>dflt</output><button id=r type=reset style='width:50px;height:30px'>r</button></form>",
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let eval = |page: &mut Page, js: &str| engine.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string();
    eval(&mut page, "c.indeterminate=true");
    engine.click_at(&mut page, 10.0, 10.0, Default::default());
    assert_eq!(eval(&mut page, "[c.indeterminate,c.checked].join()"), "false,true");
    assert_eq!(eval(&mut page, "c.indeterminate=true;c.click();[c.indeterminate,c.checked].join()"), "false,false");
    assert_eq!(eval(&mut page, "c.indeterminate=true;c.onclick=e=>e.preventDefault();c.click();[c.indeterminate,c.checked].join()"), "true,false");

    assert_eq!(eval(&mut page, "o.value='new';o.value='newer';f.reset();[o.value,o.defaultValue].join()"), "dflt,dflt");
    eval(&mut page, "o.value='clicked'");
    let at = eval(&mut page, "var b=r.getBoundingClientRect();[b.x+b.width/2,b.y+b.height/2].join()");
    let (x, y) = at.split_once(',').unwrap();
    engine.click_at(&mut page, x.parse().unwrap(), y.parse().unwrap(), Default::default());
    assert_eq!(eval(&mut page, "o.textContent"), "dflt");

    assert_eq!(eval(&mut page, "var i=document.createElement('input');i.setAttribute('value','abc');i.type='number';var a=i.value;i.type='text';[a,i.value,i.getAttribute('value')].join()"), ",,abc");
    assert_eq!(eval(&mut page, "var t=document.createElement('textarea');t.value='x\\r\\ny\\rz';JSON.stringify([t.value,t.textLength])"), "[\"x\\ny\\nz\",5]");
    assert_eq!(eval(&mut page, "var h=document.createElement('input');h.type='hidden';h.required=true;f.appendChild(h);[h.willValidate,h.validity.valid,h.validity.valueMissing,f.checkValidity()].join()"), "false,true,false,true");
}
