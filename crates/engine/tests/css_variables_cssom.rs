//! Custom properties and environment variables as pages read and use them:
//! `getComputedStyle(el).getPropertyValue('--x')` (theme and chart code
//! reads its design tokens this way) and `env()` insets in positioned
//! boxes.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 1000.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn computed_style_serves_custom_properties() {
    let (e, mut page) = load(
        "<!doctype html><style>:root { --brand: #0a84ff; --gap:  8px ; --pad: calc(var(--gap) * 2) } .card { --brand: tomato; --bad: var(--missing) }</style><div class=card><p id=p>x</p></div>",
    );
    let r = eval(
        &e,
        &mut page,
        "const cs = getComputedStyle(document.documentElement), p = getComputedStyle(document.getElementById('p')); \
         [cs.getPropertyValue('--brand'), cs.getPropertyValue('--gap'), cs.getPropertyValue('--pad'), p.getPropertyValue('--brand'), p.getPropertyValue('--gap'), '[' + p.getPropertyValue('--bad') + ']', '[' + cs.getPropertyValue('--nope') + ']'].join('|')",
    );
    assert_eq!(r, "#0a84ff|8px|calc(8px * 2)|tomato|8px|[]|[]");
    // Live: a script change shows up in the next read.
    let r = eval(&e, &mut page, "document.documentElement.style.setProperty('--gap', '12px'); getComputedStyle(document.getElementById('p')).getPropertyValue('--gap')");
    assert_eq!(r, "12px");
}

#[test]
fn computed_padding_shorthand_serializes_used_percentages_and_compresses_sides() {
    let (e, mut page) = load(r#"
        <!doctype html><style>
            @function --ten() returns <length> { result: 10px; }
            #fixed { padding: --ten(); }
            #mixed { padding: 10% 12px 10% 12px; }
            #hidden { display: none; padding: 5% 7px; }
        </style>
        <div id=fixed></div>
        <div id=wrap style="width: 200px"><div id=mixed></div><div id=hidden></div></div>
    "#);
    let r = eval(&e, &mut page, r#"
        const byId = id => document.getElementById(id);
        const fixed = getComputedStyle(byId('fixed')).padding;
        const mixed = getComputedStyle(byId('mixed'));
        const before = mixed.padding;
        byId('wrap').style.width = '100px';
        [fixed, before, mixed.padding, mixed.paddingTop, getComputedStyle(byId('hidden')).padding].join('|');
    "#);
    assert_eq!(r, "10px|20px 12px|10px 12px|10px|5% 7px");
}

#[test]
fn computed_style_refreshes_size_queries_in_custom_functions() {
    let (e, mut page) = load(
        "<!doctype html><style>\
         #container { container-type: size; width: 50px; height: 50px; }\
         @function --color() {\
           result: red;\
           @container (width = 100px) { result: green; }\
         }\
         #target { --actual: --color(); color: --color(); }\
         </style><div id=container><div id=target></div></div>",
    );
    let r = eval(&e, &mut page, "\
        const container = document.getElementById('container');\
        const computed = getComputedStyle(document.getElementById('target'));\
        const reads = [computed.getPropertyValue('--actual')];\
        container.style.width = '100px';\
        reads.push(computed.color, computed.getPropertyValue('--actual'));\
        container.style.width = '50px';\
        reads.push(computed.getPropertyValue('--actual'), computed.color);\
        reads.join('|')");
    assert_eq!(r, "red|rgb(0, 128, 0)|green|red|rgb(255, 0, 0)");
}

#[test]
fn env_insets_position_fixed_boxes() {
    let (e, mut page) = load(
        "<!doctype html><style>:root { --sab: env(safe-area-inset-bottom, 50px); --sae: env(safe-area-inset-right, 50px) } \
         #a { position: fixed; width: 10px; height: 10px; right: max(30px, var(--sae)); bottom: max(20px, var(--sab)) } \
         #b { position: fixed; width: 10px; height: 10px; left: env(unknown-variable, 40px); top: env(safe-area-inset-top, 40px) }</style><div id=a></div><div id=b></div>",
    );
    let r = eval(&e, &mut page, "['a', 'b'].map(id => { const r = document.getElementById(id).getBoundingClientRect(); return r.left + ',' + r.top; }).join(' ')");
    assert_eq!(r, "960,570 40,0");
}

#[test]
fn computed_style_serializes_interpolate_size() {
    let (e, mut page) = load("<!doctype html><div style='interpolate-size: allow-keywords'><p id=p>x</p></div><i id=i></i>");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(p).interpolateSize + ' ' + getComputedStyle(i).interpolateSize"), "allow-keywords numeric-only");
    assert_eq!(eval(&e, &mut page, "i.style.interpolateSize = 'none'; i.style.interpolateSize"), "");
}
