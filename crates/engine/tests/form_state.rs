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

    assert_eq!(eval(&mut page, "var i=document.createElement('input');i.setAttribute('value','abc');i.type='number';[i.value,i.getAttribute('value')].join()"), ",abc");
    assert_eq!(eval(&mut page, "var t=document.createElement('textarea');t.value='x\\r\\ny\\rz';JSON.stringify([t.value,t.textLength])"), "[\"x\\ny\\nz\",5]");
    assert_eq!(eval(&mut page, "var h=document.createElement('input');h.type='hidden';h.required=true;f.appendChild(h);[h.willValidate,h.validity.valid,h.validity.valueMissing,f.checkValidity()].join()"), "false,true,false,true");
}

/// A control shows what its attributes and properties say now, as a page
/// that had them from the start does.
#[test]
fn a_drawn_control_follows_its_attributes() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let load = |engine: &mut Engine, body: &str| engine.load_html(&format!("<!doctype html><body style='margin:8px'>{body}"), Url::parse("https://example.test/").unwrap(), Viewport { width: 300.0, height: 120.0 });
    let draw = |engine: &Engine, page: &mut Page| {
        engine.tick(page);
        engine.flush_display_list(page);
        let mut canvas = rabbithole_engine::gfx::Canvas::new(300, 120);
        engine.render(page, &mut canvas, 0.0, 0.0);
        canvas.data
    };
    // The page, what a script makes of it before it is drawn and after, and the same page made at once.
    let made = |ty: &str, rest: &str| format!("window.e=document.createElement('input');e.type='{ty}';{rest}document.body.appendChild(e)");
    let slider = made("range", "e.min=0;e.max=10;");
    let (number, color, date, button) = (made("number", ""), made("color", ""), made("date", ""), made("button", ""));
    let select = "<select id=e><option>one<option>two</select>";
    let list = "<select id=e size=3><option>one<option>two</select>";
    let cases: &[(&str, &str, &str, &str)] = &[
        ("", &slider, "e.setAttribute('value',2)", "<input type=range min=0 max=10 value=2>"),
        ("", &slider, "e.value=2", "<input type=range min=0 max=10 value=2>"),
        ("", &slider, "e.setAttribute('value',3);e.setAttribute('max',4)", "<input type=range min=0 max=4 value=3>"),
        ("<input id=e type=range min=0 max=10>", "", "e.setAttribute('value',2)", "<input type=range min=0 max=10 value=2>"),
        ("<input id=e type=range value=20>", "", "e.setAttribute('min',10)", "<input type=range value=20 min=10>"),
        ("<input id=e type=range value=20>", "", "e.max=40", "<input type=range value=20 max=40>"),
        ("<input id=e type=range value=20>", "", "e.removeAttribute('value')", "<input type=range>"),
        ("<input id=e value=7>", "", "e.type='range';e.max=10;e.setAttribute('value',2)", "<input type=range max=10 value=2>"),
        ("", &number, "e.setAttribute('value',7)", "<input type=number value=7>"),
        ("<input id=e type=number value=3>", "", "e.setAttribute('value',7)", "<input type=number value=7>"),
        ("<input id=e type=number value=3>", "", "e.value=7", "<input type=number value=7>"),
        ("", &color, "e.setAttribute('value','#ff0000')", "<input type=color value='#ff0000'>"),
        ("", &date, "e.setAttribute('value','2020-02-03')", "<input type=date value=2020-02-03>"),
        ("", &button, "e.setAttribute('value','go')", "<input type=button value=go>"),
        ("<input id=e value=old>", "", "e.setAttribute('value','new')", "<input value=new>"),
        ("<input id=e value=old>", "", "e.type='search';e.setAttribute('value','new')", "<input type=search value=new>"),
        ("<input id=e type=password value=old>", "", "e.setAttribute('value','longer')", "<input type=password value=longer>"),
        ("<input id=e type=checkbox>", "", "e.setAttribute('checked','')", "<input type=checkbox checked>"),
        ("<input id=e type=checkbox checked>", "", "e.removeAttribute('checked')", "<input type=checkbox>"),
        ("<input id=e type=radio>", "", "e.setAttribute('checked','')", "<input type=radio checked>"),
        ("<input id=e type=radio>", "", "e.checked=true", "<input type=radio checked>"),
        ("<progress id=e></progress>", "", "e.setAttribute('value',.25)", "<progress value=.25></progress>"),
        ("<progress id=e value=.25></progress>", "", "e.setAttribute('max',.5)", "<progress value=.25 max=.5></progress>"),
        ("<progress id=e value=.25></progress>", "", "e.value=.75", "<progress value=.75></progress>"),
        ("<progress id=e value=.25></progress>", "", "e.removeAttribute('value')", "<progress></progress>"),
        ("<meter id=e value=.25></meter>", "", "e.setAttribute('value',.75)", "<meter value=.75></meter>"),
        ("<meter id=e value=.25></meter>", "", "e.setAttribute('max',.5)", "<meter value=.25 max=.5></meter>"),
        ("<meter id=e value=.25></meter>", "", "e.setAttribute('min',.2)", "<meter value=.25 min=.2></meter>"),
        ("<meter id=e value=.25></meter>", "", "e.setAttribute('low',.5)", "<meter value=.25 low=.5></meter>"),
        ("<meter id=e value=.25></meter>", "", "e.value=.75", "<meter value=.75></meter>"),
        (select, "", "e.options[1].setAttribute('selected','')", "<select><option>one<option selected>two</select>"),
        (select, "", "e.selectedIndex=1", "<select><option>one<option selected>two</select>"),
        (list, "", "e.options[1].setAttribute('selected','')", "<select size=3><option>one<option selected>two</select>"),
        (list, "", "e.options[1].setAttribute('disabled','')", "<select size=3><option>one<option disabled>two</select>"),
        (list, "", "e.options[1].disabled=true", "<select size=3><option>one<option disabled>two</select>"),
    ];
    let mut wrong = Vec::new();
    for (body, before, change, at_once) in cases {
        let mut page = load(&mut engine, body);
        engine.eval_in_page(&mut page, before);
        let first = draw(&engine, &mut page);
        engine.eval_in_page(&mut page, change);
        let then = draw(&engine, &mut page);
        if then == first { wrong.push(format!("{body} {change}: nothing changed")); }
        let mut same = load(&mut engine, at_once);
        if then != draw(&engine, &mut same) { wrong.push(format!("{body} {change}: not as {at_once}")); }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
