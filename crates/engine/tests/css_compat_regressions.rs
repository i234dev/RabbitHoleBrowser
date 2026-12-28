//! Regressions found by the merged compat run: empty function results,
//! `white-space-collapse` keywords, `block math` in Typed OM and
//! `named-feature()`.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn empty_function_result_equals_an_empty_custom_property() {
    let (e, mut page) = load(
        "<!doctype html><style>@function --f() { result:; } #t { --actual: --f(); --expected:; }</style><div id=t></div>",
    );
    let js = "const c = getComputedStyle(document.getElementById('t')); String(c.getPropertyValue('--actual') === c.getPropertyValue('--expected'))";
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn white_space_collapse_accepts_discard_and_preserve_spaces() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); ['discard', 'preserve-spaces'].map(k => { d.style.whiteSpaceCollapse = ''; d.attributeStyleMap.set('white-space-collapse', new CSSKeywordValue(k)); const r = d.attributeStyleMap.get('white-space-collapse'); return d.style.whiteSpaceCollapse + '/' + r.value; }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "discard/discard preserve-spaces/preserve-spaces");
}

#[test]
fn block_math_is_not_a_keyword_in_typed_om() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); d.style.display = 'block math'; const r = d.attributeStyleMap.get('display'); Object.prototype.toString.call(r) + ' ' + getComputedStyle(d).display";
    assert_eq!(eval(&e, &mut page, js), "[object CSSStyleValue] block");
}

#[test]
fn supports_named_feature() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "[CSS.supports('named-feature(anchor-position-follows-transforms)'), CSS.supports('named-feature(unknown-feature)')].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true false");
}

#[test]
fn inline_style_display_keeps_layout_function() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); const out = []; for (const v of ['layout(test1)', 'layout()', 'layout(a, b)']) { d.style.display = ''; d.style.display = v; out.push(d.style.display); } out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "layout(test1)||");
}

#[test]
fn pseudo_element_box_quads_cover_generated_boxes() {
    let (e, mut page) = load(
        "<!doctype html><style>#h { position: absolute; left: 100px; top: 50px; } #h::before { content: 'b'; display: inline-block; width: 48px; height: 20px; } #h::after { content: 'a'; position: absolute; right: -18px; top: 0; width: 10px; height: 10px; }</style><button id=h>x</button>",
    );
    let js = "const h = document.getElementById('h'); ['::before', '::after'].map(t => { const q = h.pseudo(t).getBoxQuads()[0].getBounds(); return t + ':' + (q.width > 0 && q.height > 0); }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "::before:true ::after:true");
}

#[test]
fn text_decoration_thickness_percent_is_computed_as_a_percentage() {
    let (e, mut page) = load("<!doctype html><div id=d style='text-decoration-thickness: 10%'></div>");
    let js = "const m = document.getElementById('d').computedStyleMap().get('text-decoration-thickness'); getComputedStyle(document.getElementById('d')).textDecorationThickness + ' ' + m.unit";
    assert_eq!(eval(&e, &mut page, js), "10% percent");
}

#[test]
fn text_emphasis_position_rejects_numeric_typed_values() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); let threw = false; try { d.attributeStyleMap.set('text-emphasis-position', CSS.px(3)); } catch (x) { threw = x instanceof TypeError; } String(threw)";
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn logical_properties_test_prefixed_horizontal_bt() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    assert_eq!(eval(&e, &mut page, "String(CSS.supports('-webkit-writing-mode', 'horizontal-bt'))"), "true");
}

#[test]
fn outline_offset_computes_snapped() {
    let (e, mut page) = load("<!doctype html><div id=d style='outline: solid 0.5px blue; outline-offset: 0.5px'></div>");
    let js = "const s = getComputedStyle(document.getElementById('d')); s.outlineOffset + ' ' + s.outlineWidth";
    assert_eq!(eval(&e, &mut page, js), "1px 1px");
}

#[test]
fn z_index_preserves_large_integers_through_serialization() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = r#"
        const t = document.getElementById('t');
        t.style.cssText = 'z-index: 2147483644;';
        const results = [t.style.cssText, getComputedStyle(t).zIndex];
        t.style.zIndex = '-2147483645';
        results.push(t.style.zIndex, getComputedStyle(t).zIndex);
        t.style.setProperty('--level', '2147483645');
        t.style.zIndex = 'var(--level)';
        results.push(t.style.getPropertyValue('--level'), getComputedStyle(t).zIndex);
        t.style.zIndex = 'calc(2147483644 + 1)';
        results.push(t.style.zIndex, getComputedStyle(t).zIndex);
        results.join('|')
    "#;
    assert_eq!(
        eval(&e, &mut page, js),
        "z-index: 2147483644;|2147483644|-2147483645|-2147483645|2147483645|2147483645|calc(2147483645)|2147483645",
    );
}

#[test]
fn integer_cssom_rejects_non_integer_tokens_before_canonicalization() {
    let (e, mut page) = load("<!doctype html><style>#t { z-index: 4; z-index: 1e1 }</style><div id=t></div>");
    let js = r#"
        const t = document.getElementById('t');
        const errors = [];
        if (getComputedStyle(t).zIndex !== "4") errors.push('sheet');
        for (const prop of ['z-index', 'order', 'column-count', 'widows', 'orphans']) {
            t.style.setProperty(prop, '7', 'important');
            for (const invalid of ['1e1', '1.1E+1', '10.0', '10.1', '10px', 'none', 'auto 1']) {
                if (CSS.supports(prop, invalid)) errors.push(prop + ' supports ' + invalid);
                t.style.setProperty(prop, invalid);
                if (t.style.getPropertyValue(prop) !== '7' || !t.style.getPropertyPriority(prop))
                    errors.push(prop + ' replaced by ' + invalid);
            }
            t.style.setProperty(prop, 'calc(1.1e1 + 0.5)');
            if (getComputedStyle(t).getPropertyValue(prop) !== '12') errors.push(prop + ' calc');
        }
        t.style.cssText = 'z-index: 9; z-index: 1.0; order: -7; order: 1e0;';
        if (t.style.zIndex !== '9' || t.style.order !== '-7') errors.push('cssText');
        errors.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "");
}

#[test]
fn integer_cssom_preserves_number_type_through_substitutions() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = r#"
        const t = document.getElementById('t');
        const read = () => getComputedStyle(t).zIndex;
        t.style.cssText = '--n: 1e1; z-index: var(--n)';
        const result = [read()];
        t.style.zIndex = 'calc(var(--n))';
        result.push(read());
        t.style.zIndex = 'var(--missing, 1.0)';
        result.push(read());
        t.style.setProperty('--n', '-7');
        t.style.zIndex = 'var(--n)';
        result.push(read());
        t.style.zIndex = 'calc(-1.5)';
        result.push(read());
        result.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "auto|10|auto|-7|-1");
}

#[test]
fn integer_cssom_uses_property_grammar_and_preserves_pending_values() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = r#"
        const t = document.getElementById('t');
        t.style.initialLetter = '1.1 1e1';
        t.style.animationTimingFunction = 'steps(calc(0/0), jump-none)';
        t.style.zIndex = 'random(--limit, 25, 50)';
        const result = [t.style.initialLetter, t.style.animationTimingFunction, t.style.zIndex];
        t.style.initialLetter = '1.1 calc(10.1)';
        result.push(getComputedStyle(t).initialLetter);
        t.style.animationTimingFunction = 'steps(calc(1), jump-none)';
        result.push(getComputedStyle(t).animationTimingFunction);
        t.style.zIndex = 'sibling-index()';
        result.push(getComputedStyle(t).zIndex);
        result.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "||random(--limit, 25, 50)|1.1 10|steps(2, jump-none)|1");
}

#[test]
fn counter_cssom_keeps_defaults_escaped_names_and_calculations() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = r#"
        const s = document.getElementById('t').style;
        s.counterIncrement = 'chapter section -3';
        s.counterReset = 'chapter reversed(sec) page calc(-2.5)';
        s.counterSet = 'a\\ 8 9 b';
        s.counterIncrement = 'none item';
        [s.counterIncrement, s.counterReset, s.counterSet].join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "chapter 1 section -3|chapter 0 reversed(sec) page calc(-2.5)|a\\ 8 9 b 0");
}

#[test]
fn stylesheet_integer_declarations_use_the_same_validation_as_inline_style() {
    let (e, mut page) = load("<!doctype html><style>#t { z-index: 4; order: 2 }</style><div id=t></div>");
    let js = r#"
        const s = document.styleSheets[0].cssRules[0].style;
        const t = document.getElementById('t');
        s.zIndex = '1e1';
        s.setProperty('order', 'none');
        const result = [s.zIndex, s.order, getComputedStyle(t).zIndex];
        s.cssText = 'z-index: 7; z-index: 3px; orphans: 3; orphans: 1e1; counter-reset: item;';
        result.push(s.zIndex, s.orphans, s.counterReset);
        s.zIndex = 'calc(1.0e1 + 0.5)';
        result.push(getComputedStyle(t).zIndex);
        result.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "4|2|4|7|3|item 0|11");
}

#[test]
fn typed_box_lengths_are_computed_before_layout_resolution() {
    let (e, mut page) = load(r#"<!doctype html><style>
      #parent { width:400px; height:200px }
      #box { position:relative; width:var(--size); --size:50%; left:10%; margin-left:12.5%; padding-top:5%; }
    </style><div id=parent><div id=box></div></div>"#);
    let js = r#"
      const box = document.getElementById('box'), map = box.computedStyleMap(), resolved = getComputedStyle(box);
      const values = ['width','height','inline-size','left','margin-left','padding-block-start'].map(p => String(map.get(p)));
      values.push(map.get('width').unit, map.get('height').constructor.name, resolved.width, resolved.left, resolved.marginLeft, resolved.paddingTop);
      box.style.setProperty('--size','25%');
      document.getElementById('parent').style.width = '200px';
      values.push(map.get('width'), resolved.width, map.get('margin-inline-start'), resolved.marginLeft);
      values.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "50%|auto|50%|10%|12.5%|5%|percent|CSSKeywordValue|200px|40px|50px|20px|25%|50px|12.5%|25px");
}

#[test]
fn typed_box_lengths_follow_logical_axes_and_zoom() {
    let (e, mut page) = load(r#"<!doctype html><style>
      #box { writing-mode:vertical-rl; direction:rtl; zoom:2; height:60%; width:12px;
        margin-bottom:12.5%; padding-left:6.25%; min-height:20%; max-width:none; }
    </style><div id=box></div>"#);
    let js = r#"
      const box = document.getElementById('box'), map = box.computedStyleMap();
      const out = ['inline-size','block-size','min-inline-size','max-block-size','margin-inline-start','padding-block-end'].map(p => String(map.get(p)));
      box.style.writingMode = 'horizontal-tb';
      box.style.marginLeft = 'calc(25% - 3px)';
      const mixed = map.get('margin-left');
      const sub = mixed.values[1];
      out.push(map.get('inline-size'), map.get('block-size'), mixed.constructor.name, mixed.values[0],
        sub.constructor.name, sub.value, sub.to('px'));
      out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "60%|12px|20%|none|12.5%|6.25%|12px|60%|CSSMathSum|25%|CSSMathNegate|3px|-3px");
}

#[test]
fn typed_box_calculations_keep_percentages_and_intrinsic_bases() {
    let (e, mut page) = load("<!doctype html><div id=box></div>");
    let js = r#"
      const box = document.getElementById('box'), map = box.computedStyleMap();
      box.style.fontSize = '10px';
      const out = ['calc-size(any, 10% + 2em)', 'calc-size(calc-size(1in, size * 2), size)',
        'calc-size(calc(10px + 25%), min(5px, 1em))'].map(text => {
        box.style.width = text;
        return String(map.get('width'));
      });
      box.style.display = 'grid';
      box.style.gridTemplateColumns = 'repeat(2, 1fr)';
      out.push(map.get('grid-template-columns'));
      out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "calc-size(any, 10% + 20px)|calc-size(calc-size(96px, 2 * size), size)|calc-size(calc(25% + 10px), 5px)|repeat(2, 1fr)");
}

#[test]
fn negative_box_calculations_apply_in_layout_and_typed_om() {
    let (e, mut page) = load("<!doctype html><div style='width:300px'><div id=box style='height:20px'></div></div>");
    let js = r#"
      const box = document.getElementById('box'), map = box.attributeStyleMap, computed = box.computedStyleMap();
      const out = [CSS.supports('width','-5px'), CSS.supports('width','calc(-5px)')];
      box.style.width = 'calc(-5px)';
      out.push(box.offsetWidth);
      map.set('width', CSS.percent(-10));
      map.set('min-height', CSS.em(-1));
      map.set('padding-left', CSS.percent(-1));
      out.push(map.get('width').constructor.name, computed.get('width'), computed.get('min-height'), computed.get('padding-left'), box.offsetWidth);
      box.style.width = 'calc(50% - 25px)';
      out.push(box.offsetWidth);
      out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "false|true|0|CSSMathSum|0%|0px|0%|0|125");
}

#[test]
fn object_positions_validate_axis_order_and_resolve_logical_edges_late() {
    let (e, mut page) = load("<!doctype html><style>#box { object-position: center; }</style><div id=box></div>");
    let js = r#"
      const box = document.getElementById('box'), rule = document.styleSheets[0].cssRules[0];
      const out = [rule.style.objectPosition];
      rule.style.objectPosition = 'top 20px x-start 10%';
      out.push(rule.style.objectPosition, getComputedStyle(box).objectPosition);
      box.style.direction = 'rtl';
      out.push(getComputedStyle(box).objectPosition);
      box.style.objectPosition = 'y-start';
      out.push(box.style.objectPosition, getComputedStyle(box).objectPosition);
      box.style.writingMode = 'vertical-rl';
      out.push(getComputedStyle(box).objectPosition);
      box.style.writingMode = 'sideways-lr';
      out.push(getComputedStyle(box).objectPosition);
      for (const bad of ['right left', 'left 10px top', 'bottom 20%', 'auto']) {
        box.style.objectPosition = bad;
        if (CSS.supports('object-position', bad) || box.style.objectPosition !== 'center y-start') throw new Error('accepted ' + bad);
      }
      box.style.objectPosition = 'var(--pos)';
      box.style.setProperty('--pos','x-end 5px y-start 25%');
      out.push(box.style.objectPosition, getComputedStyle(box).objectPosition);
      out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "center center|x-start 10% top 20px|10% 20px|90% 20px|center y-start|50% 0%|50% 100%|50% 0%|var(--pos)|calc(100% - 5px) 25%");
}

#[test]
fn sheet_selector_class_prefix_observes_whole_dash_runs_and_mutations() {
    let (e, mut page) = load(r#"<!doctype html>
        <style>
          #box { color: red }
          #box:has(> .icon-*) { color: green }
          #box:has(> .icon--*) { color: blue }
        </style>
        <div id="box"><i></i></div>"#);
    let got = eval(&e, &mut page, r#"(() => {
        const box = document.getElementById('box'), i = box.firstElementChild, result = [];
        for (const value of ['icon-', 'other icon-a', 'icon--a', 'icon---a', 'icon-a-b']) {
            i.className = value;
            result.push(i.matches('.icon-*'), getComputedStyle(box).color);
        }
        result.push(CSS.supports('selector(:is(:has(:unknown, b), div))'));
        result.push(box.matches(':is(:has(:unknown, b), div)'));
        return result.join('/');
    })()"#);
    assert_eq!(got, "false/rgb(255, 0, 0)/true/rgb(0, 128, 0)/false/rgb(0, 0, 255)/false/rgb(255, 0, 0)/true/rgb(0, 128, 0)/false/true");
}

#[test]
fn sheet_selector_has_rejects_bad_arguments_but_keeps_forgiving_lists_inside() {
    let (e, mut page) = load("<!doctype html><div><b></b></div>");
    let got = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div');
        const sheet = new CSSStyleSheet();
        const invalid = ['', 'b,', 'b, 42', ', b', 'b, :unsupported', '> ', ':not(:has(b))',
            ':has(b)', 'b:before', 'b::before', '::part(item)', 'b::slotted(i)'];
        const result = invalid.map(value => {
            const selector = 'div:has(' + value + ')';
            sheet.replaceSync(selector + ' {}');
            try { d.matches(selector); return 'parsed'; }
            catch (e) { return e.name === 'SyntaxError' && sheet.cssRules.length === 0 ? '' : 'wrong error ' + value; }
        });
        return [result.filter(Boolean).join(','), d.matches(':has(:is(:has(b), b))'),
                d.matches(':has(:where(::before, i))'), d.matches(':is(:has(, b), div)')].join('/');
    })()"#);
    assert_eq!(got, "/true/false/true");
}

#[test]
fn sheet_selector_matches_each_relative_combinator_from_the_subject() {
    let (e, mut page) = load(r#"<!doctype html><main>
        <section><i id="label"></i></section>
        <aside><div><b></b></div></aside>
        <nav><span></span></nav>
    </main>
    <style>
        section:has(+ aside .active) #label { color: green }
        section:has(~ nav > .active) #label { color: blue }
    </style>"#);
    let got = eval(&e, &mut page, r#"(() => {
        const match = s => document.querySelector('section').matches(':has(' + s + ')');
        const b = document.querySelector('b'), span = document.querySelector('span');
        const label = document.getElementById('label');
        const color = () => getComputedStyle(label).color;
        const results = ['+ aside div > b', '+ aside + nav > span', '~ nav span', '> i',
            '+ nav span', '+ aside > b', 'section i', 'main i', '> i + aside'].map(match);
        b.className = 'active';
        results.push(color());
        span.className = 'active';
        results.push(color());
        span.remove();
        results.push(color());
        b.className = '';
        results.push(color());
        return results.join('/');
    })()"#);
    assert_eq!(got, "true/true/true/true/false/false/false/false/false/rgb(0, 128, 0)/rgb(0, 0, 255)/rgb(0, 128, 0)/rgb(0, 0, 0)");
}

#[test]
fn sheet_selector_filters_invalid_lists_in_source_and_nested_groups() {
    let (e, mut page) = load(r#"<style id="s">
        [a='x' i i] { color: red }
        .good, :nth-child(n-b1) { width: 7px }
        [a='x'i] { color: green }
        @media all { [a i=x] {} :nth-of-type(2n + 1) {} }
    </style><div class=good a=X></div>"#);
    let got = eval(&e, &mut page, r#"(() => {
        const list = document.getElementById('s').sheet.cssRules;
        const el = document.querySelector('.good');
        return [list.length, list[1].cssRules?.length, getComputedStyle(el).color].join('/');
    })()"#);
    assert_eq!(got, "2/1/rgb(0, 128, 0)");
}

#[test]
fn sheet_selector_replacement_and_insertion_use_the_same_namespace_and_forgiving_lists() {
    let (e, mut page) = load("<body></body>");
    let got = eval(&e, &mut page, r#"(() => {
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('@namespace t "urn:test"; t|p {} z|x {} :is(.a, [a=x q]) {} :nth-last-child(+ n + 4) {}');
        const result = [sheet.cssRules.length];
        for (const selector of ['t|p', 'z|p', ':is(.a,[a=x q])', ':nth-last-child(+ n + 4)']) {
            try { sheet.insertRule(selector + ' {}', sheet.cssRules.length); result.push('ok'); }
            catch(e) { result.push(e.name); }
        }
        return result.join('/');
    })()"#);
    assert_eq!(got, "3/ok/SyntaxError/ok/SyntaxError");
}

#[test]
fn typed_numeric_conversions_reduce_the_live_tree_with_canonical_units() {
    let (e, mut page) = load("<!doctype html>");
    let got = eval(&e, &mut page, r#"(() => {
        const product = (...xs) => new CSSMathProduct(...xs);
        const inverse = x => new CSSMathInvert(x);
        const length = CSS.in(1);
        const low = new CSSMathMin(length, CSS.px(72));
        const high = new CSSMathMax(length, CSS.px(72));
        const limit = new CSSMathClamp(high, CSS.px(48), low);
        if (low.to('pt').value !== 54 || high.to('pt').value !== 72 ||
            limit.to('px').value !== 96) return 'comparison';
        const area = product(length, CSS.em(2));
        const ratio = product(area, inverse(product(CSS.em(3), CSS.px(16))));
        const time = product(new CSSMathMax(area, product(CSS.px(60), CSS.em(3))),
            inverse(area), CSS.s(2));
        if (ratio.to('number').value !== 4 || time.to('ms').value !== 2000) return 'powers';
        length.value = .25;
        if (ratio.to('number').value !== 1 || time.to('ms').value !== 7500) return 'mutation';
        const lengths = new CSSMathSum(length, CSS.em(2));
        const scaled = product(lengths, inverse(CSS.px(12)), CSS.px(6));
        const terms = scaled.toSum().values;
        if (terms.length !== 2 || !terms[0].equals(CSS.em(1)) || !terms[1].equals(CSS.px(12)))
            return 'sum';
        const doubled = new CSSMathSum(scaled, scaled).toSum('pt', 'em').values;
        return doubled[0].equals(CSS.pt(18)) && doubled[1].equals(CSS.em(2)) ? 'ok' : 'alias';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_numeric_conversions_reject_unresolved_units_and_empty_lists() {
    let (e, mut page) = load("<!doctype html>");
    let got = eval(&e, &mut page, r#"(() => {
        for (const C of [CSSMathMin, CSSMathMax, CSSMathSum, CSSMathProduct]) {
            try { new C(); return 'empty ' + C.name; }
            catch (e) { if (!(e instanceof DOMException) || e.name !== 'SyntaxError') return C.name; }
        }
        for (const unit of ['constructor', '__proto__']) {
            try { CSS.px(1).to(unit); return unit; }
            catch (e) { if (!(e instanceof DOMException) || e.name !== 'SyntaxError') return unit; }
        }
        const lengths = new CSSMathSum(CSS.em(1), CSS.px(2));
        for (const v of [
            new CSSMathMin(CSS.px(4), CSS.em(1)),
            new CSSMathClamp(CSS.px(1), CSS.percent(10), CSS.px(4)),
            new CSSMathProduct(CSS.px(1), CSS.px(3)),
            new CSSMathProduct(CSS.em(1), new CSSMathInvert(CSS.px(1))),
            new CSSMathInvert(lengths), new CSSMathInvert(CSS.px(1))
        ]) {
            for (const f of [() => v.toSum(), () => v.to('px'), () => v.to('number')]) {
                try { f(); return 'accepted ' + v; } catch (e) { if (!(e instanceof TypeError)) return e.name; }
            }
        }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_numeric_parser_simplifies_without_flattening_dimensional_products() {
    let (e, mut page) = load("<!doctype html>");
    let got = eval(&e, &mut page, r#"(() => {
        const parse = s => CSSNumericValue.parse(s);
        const length = parse('calc(2 * (1in + 3px))');
        if (!(length instanceof CSSMathSum) || length.values.length !== 1 ||
            !length.values[0].equals(CSS.px(198))) return 'canonical sum';
        const mixed = parse('calc(1em - 8px + 3px + 1vh)').values;
        if (mixed.length !== 3 || !(mixed[1] instanceof CSSMathNegate) ||
            !mixed[1].value.equals(CSS.px(5)) || mixed[2].unit !== 'vh') return 'subtraction';
        const scaled = parse('calc((1em + 2px) / 2)').values;
        if (!scaled[0].equals(CSS.em(.5)) || !scaled[1].equals(CSS.px(1))) return 'distribution';
        const ratio = parse('calc(4px / 2px)');
        if (!(ratio instanceof CSSMathProduct) || !(ratio.values[1] instanceof CSSMathInvert) ||
            !ratio.to('number').equals(CSS.number(2))) return 'inverse';
        if (!parse('min(2in, 1px)').equals(CSS.px(1)) ||
            !parse('clamp(10px, 2px, 1px)').equals(CSS.px(10)) ||
            !(parse('min(2em, 1px)') instanceof CSSMathMin) ||
            !(parse('max(20%, 10%)') instanceof CSSMathMax)) return 'comparison';
        if (!parse('1in').equals(CSS.in(1)) || !parse('calc(1in)').values[0].equals(CSS.px(96)))
            return 'literal';
        for (const bad of ['calc(1s + 1px)', 'calc(constructor)', 'calc(1+ 2)']) {
            try { parse(bad); return bad; } catch (e) { if (e.name !== 'SyntaxError') return e.name; }
        }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_arithmetic_reduces_like_terms_of_the_receiver() {
    let (e, mut page) = load("<!doctype html>");
    let got = eval(&e, &mut page, r#"(() => {
        const sum = new CSSMathSum(CSS.px(8), CSS.px(2));
        const product = new CSSMathProduct(CSS.px(4), 3);
        const low = new CSSMathMin(CSS.px(8), CSS.px(2));
        const high = new CSSMathMax(CSS.px(8), CSS.px(2));
        for (const [result, expected] of [
            [sum.add(), 10], [sum.add(CSS.px(5), CSS.px(-2)), 13], [sum.sub(CSS.px(7)), 3],
            [product.mul(2), 24], [product.div(3, 2), 2],
            [low.min(CSS.px(1)), 1], [high.max(CSS.px(1)), 8],
            [new CSSMathProduct(2, 4).mul(CSS.px(3)), 24]
        ]) {
            if (!(result instanceof CSSUnitValue) || result.unit !== 'px' || result.value !== expected)
                return result.constructor.name + ' ' + result + ' expected ' + expected + 'px';
        }
        const updated = new CSSMathSum(8, 2);
        updated.values[0].value = 10;
        if (updated.sub(2, 3).value !== 7 || updated.values.length !== 2) return 'mutation';
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_arithmetic_keeps_nested_arguments_and_compound_dimensions() {
    let (e, mut page) = load("<!doctype html>");
    let got = eval(&e, &mut page, r#"(() => {
        for (const [C, op] of [[CSSMathSum,'add'], [CSSMathProduct,'mul'], [CSSMathMin,'min'], [CSSMathMax,'max']]) {
            const left = new C(2, 3), right = new C(4, 5);
            const value = left[op](right);
            if (!(value instanceof C) || value.values.length !== 3 || value.values[2] !== right ||
                left.values.length !== 2 || right.values.length !== 2) return op;
        }
        const product = new CSSMathProduct(CSS.px(2), CSS.px(3)).mul(4);
        if (!(product instanceof CSSMathProduct) || product.type().length !== 2) return 'dimensions';
        const mixed = new CSSMathSum(CSS.px(10), CSS.percent(1)).add(CSS.px(2));
        if (!(mixed instanceof CSSMathSum) || mixed.values.length !== 3) return 'mixed';
        try { new CSSMathProduct(1, 2).div(0); return 'zero'; } catch (e) { if (!(e instanceof RangeError)) return e.name; }
        try { mixed.add(CSS.deg(2)); return 'angle'; } catch (e) { if (!(e instanceof TypeError)) return e.name; }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_properties_require_a_compatible_value_and_preserve_the_old_declaration() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'), m = t.attributeStyleMap;
        const transform = new CSSTransformValue([new CSSTranslate(CSS.px(8), CSS.px(3))]);
        const out = [];
        for (const [name, text, bad] of [
            ['filter', 'blur(3px)', CSS.px(2)],
            ['filter', 'none', transform],
            ['stroke-opacity', '0.5', transform],
            ['margin', '12px', CSS.px(3)],
            ['background', 'red', CSS.percent(5)],
            ['border-block-start', 'solid 2px', CSS.px(3)],
            ['grid-row-start', '3', CSS.number(2)],
            ['grid-column-end', 'span 2', new CSSMathSum(CSS.number(1), CSS.number(2))],
            ['grid-template-columns', '10px', CSS.number(0)],
            ['grid-auto-rows', '1fr', CSS.fr(-2)],
            ['offset-rotate', 'auto', CSS.number(0)]
        ]) {
            m.set(name, text);
            const old = t.style.getPropertyValue(name);
            let rejected = false;
            try { m.set(name, bad); } catch (err) { rejected = err instanceof TypeError; }
            if (!old || !rejected || t.style.getPropertyValue(name) !== old) out.push(name);
        }
        m.set('transform', transform);
        m.set('grid-auto-rows', CSS.fr(2));
        out.push(m.get('transform').constructor.name, String(m.get('grid-auto-rows')));
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "CSSTransformValue|2fr");
}

#[test]
fn typed_lists_reject_whole_declarations_without_mutating_the_map() {
    let (e, mut page) = load("<!doctype html><div></div>");
    let got = eval(&e, &mut page, r#"(() => {
        const sheet = new CSSStyleSheet(); sheet.replaceSync('div{}');
        const el = document.querySelector('div'), rule = sheet.cssRules[0];
        const key = 'transition-duration';
        for (const [style, map] of [[el.style, el.attributeStyleMap], [rule.style, rule.styleMap]]) {
            const reject = (method, property, ...values) => {
                const before = style.cssText;
                try { map[method](property, ...values); return false; }
                catch (err) { return err instanceof TypeError && style.cssText === before; }
            };
            map.set(key, '5s');
            for (const value of ['inherit', 'revert-layer', 'in\\68 erit', 'var(--time)', 'v\\61 r(--t)',
                    'calc(1s + var(--t))', 'env(time, 1s)', 'attr(data-t type(<time>))',
                    new CSSKeywordValue('initial'), new CSSUnparsedValue([]), new CSSUnparsedValue(['1s'])]) {
                if (!reject('append', key, value)) return 'append ' + value;
                if (!reject('set', key, CSS.s(1), value)) return 'set ' + value;
            }
            if (!reject('append', 'transition', 'opacity 1s') || !reject('append', 'animation', 'spin 2s') ||
                !reject('set', 'transition', 'opacity 1s', 'color 1s') || !reject('set', 'animation', 'foo 1s', 'bar 2s'))
                return 'shorthand';
            for (const current of ['transition:var(--t)', key + ':var(--t)', key + ':inherit',
                    key + ':2s;transition:var(--t)', 'transition:var(--t)!important;' + key + ':3s']) {
                style.cssText = current;
                const prev = style.cssText;
                map.append(key);
                if (prev !== style.cssText || !reject('append', key, '4s')) return 'existing ' + current;
            }
            style.cssText = 'transition:var(--t);' + key + ':3s';
            map.append(key, '4s, 5s', CSS.s(6));
            if (map.getAll(key).map(String).join(',') !== '3s,4s,5s,6s') return 'override ' + style.cssText;
        }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_lists_distinguish_strings_and_escaped_names_from_substitution() {
    let (e, mut page) = load("<!doctype html><div></div>");
    let got = eval(&e, &mut page, r#"(() => {
        const el = document.querySelector('div'), map = el.attributeStyleMap;
        map.append('animation-name', '"inherit"', new CSSKeywordValue('a,b'), new CSSKeywordValue('var(--d)'));
        const names = map.getAll('animation-name');
        if (names.length !== 3 || names[1].value !== 'a,b' || names[2].value !== 'var(--d)') return el.style.cssText;
        map.append('transition-duration', '1s /* var(--d) */', '2s');
        if (map.getAll('transition-duration').map(String).join(',') !== '1s,2s') return el.style.cssText;
        map.append('background-image', 'url("var(--picture)")', 'url(inherit)');
        const images = map.getAll('background-image');
        if (images.length !== 2 || images.some(image => !(image instanceof CSSImageValue)))
            return 'URL ' + el.style.backgroundImage;
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_compound_values_round_trip_as_property_bound_values() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'), m = t.attributeStyleMap;
        const names = [['margin','5px'], ['background','green'], ['border-radius','7px'], ['grid-row-start','2']];
        const out = [];
        for (const [name, text] of names) {
            const original = CSSStyleValue.parse(name, text);
            m.set(name, original);
            out.push(original.constructor.name, m.get(name).constructor.name);
            try { m.set('width', original); out.push('accepted'); } catch (err) {
                if (!(err instanceof TypeError)) out.push('wrong exception');
            }
        }
        m.set('grid-row-start', new CSSKeywordValue('auto'));
        out.push(m.get('grid-row-start').constructor.name);
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), format!("{}CSSKeywordValue", "CSSStyleValue|".repeat(8)));
}

#[test]
fn svg_stroke_properties_keep_numeric_types_and_ranges() {
    let (e, mut page) = load("<!doctype html><svg><path id=s style='font-size:10px'/></svg>");
    let js = "const t = document.getElementById('s'), m = t.attributeStyleMap, c = t.computedStyleMap();
        const bad = [];
        for (const [name, value] of [
            ['stroke-width', CSS.s(1)], ['stroke-dashoffset', CSS.deg(1)],
            ['stroke-dasharray', CSS.fr(1)], ['stroke-miterlimit', CSS.px(1)],
            ['stroke-miterlimit', new CSSMathSum(CSS.percent(3), CSS.percent(1))]
        ]) {
            try { m.set(name, value); bad.push(name); } catch (e) {
                if (!(e instanceof TypeError)) bad.push('wrong exception');
            }
        }
        const out = [bad.join(',')];
        for (const [name, value] of [
            ['stroke-miterlimit', new CSSMathSum(CSS.number(2), CSS.number(3))],
            ['stroke-miterlimit', CSS.number(-1)],
            ['stroke-width', CSS.em(-2)],
            ['stroke-width', CSS.number(3)],
            ['stroke-dasharray', CSS.percent(-10)],
            ['stroke-dasharray', new CSSMathSum(CSS.number(3), CSS.number(4))],
            ['stroke-dashoffset', CSS.percent(-3)]
        ]) {
            m.set(name, value);
            out.push(m.get(name).constructor.name, String(c.get(name)));
        }
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "|CSSMathSum|5|CSSMathSum|0|CSSMathSum|0px|CSSUnitValue|3px|CSSMathSum|0%|CSSMathSum|7px|CSSUnitValue|-3%");
}

#[test]
fn svg_stroke_metrics_validate_the_whole_list_and_compute_before_inheritance() {
    let (e, mut page) = load("<!doctype html><svg style='font-size:10px; stroke-width:calc(1em + 2px)'><g id=t style='font-size:20px; stroke-dasharray:1, 2em 3%'><path id=p stroke-dashoffset='calc(3px - 8px)'/></g></svg>");
    let js = "const t = document.getElementById('t'), p = document.getElementById('p');
        const out = [getComputedStyle(t).strokeWidth, getComputedStyle(p).strokeDashoffset];
        for (const bad of ['1, -2', ', 3', '4,', '1,, 2', '1 none', 'auto', 'calc(4s)']) {
            if (CSS.supports('stroke-dasharray', bad)) out.push(bad);
            t.style.strokeDasharray = bad;
        }
        out.push(getComputedStyle(t).strokeDasharray);
        t.style.setProperty('--width', '4px');
        t.style.strokeWidth = 'calc(var(--width) + 2px)';
        t.style.strokeWidth = '-3px';
        out.push(getComputedStyle(t).strokeWidth);
        t.style.strokeDasharray = 'none';
        out.push(getComputedStyle(t).strokeDasharray);
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "12px|-5px|1px, 40px, 3%|6px|none");
}

#[test]
fn corner_radius_values_reject_negative_literals_and_handle_zero() {
    let (e, mut page) = load("<!doctype html><div id=t style='border-top-left-radius:7px'></div>");
    let js = "const t = document.getElementById('t'), m = t.attributeStyleMap;
        const out = [CSS.supports('border-radius', '-2px'), CSS.supports('border-top-left-radius', 'calc(-2px)')];
        t.style.borderTopLeftRadius = '-1px';
        out.push(t.style.borderTopLeftRadius);
        m.set('border-top-left-radius', CSS.px(0));
        out.push(String(m.get('border-top-left-radius')));
        m.set('border-bottom-right-radius', CSS.em(-2));
        out.push(m.get('border-bottom-right-radius').constructor.name, getComputedStyle(t).borderBottomRightRadius);
        m.set('border-start-end-radius', CSS.percent(-5));
        out.push(m.get('border-start-end-radius').constructor.name, getComputedStyle(t).borderTopRightRadius);
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "false|true|7px|0px|CSSMathSum|0px|CSSMathSum|0%");
}

#[test]
fn shorthand_radii_reject_a_negative_component_even_on_the_second_axis() {
    let (e, mut page) = load("<!doctype html><style>#t{border-radius:8px 9px / 10px 11px; border-radius:4px / -2px}</style><div id=t></div>");
    let js = "const t = document.getElementById('t');
        const out = [getComputedStyle(t).borderTopLeftRadius, getComputedStyle(t).borderTopRightRadius];
        t.style.borderRadius = 'var(--r)';
        t.style.setProperty('--r', '0 4px / calc(-3px) 7px');
        t.style.borderRadius = '-1px 5px';
        out.push(t.style.borderRadius, getComputedStyle(t).borderTopLeftRadius, getComputedStyle(t).borderTopRightRadius);
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "8px 10px|9px 11px|var(--r)|0px|4px 7px");
}

#[test]
fn generated_content_rejects_bad_lists_before_mutating_a_declaration() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = r#"
        const s = document.getElementById('d').style;
        s.content = '"kept"';
        const invalid = ['attr()', 'counter(foo, none)', 'counters(item)', 'counter(n, symbols(numeric "a"))',
                         'none / "alt"', '/ "alt"', '"x" /', '"x" / "alt" / "more"',
                         'counter(n) / open-quote', '"x" / url("image.png")'];
        invalid.every(v => {
            s.content = v;
            return !CSS.supports('content', v) && s.content === '"kept"';
        })
    "#;
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn generated_content_keeps_alt_counters_and_escapes_in_cssom() {
    let (e, mut page) = load("<!doctype html><span id=d>body</span>");
    let js = r#"
        const d = document.getElementById('d'), w = d.offsetWidth;
        d.style.content = 'counter(\\}, DeCiMaL) "x" / "name " counters(i, ".", symbols(symbolic "a"))';
        const expected = 'counter(\\}) "x" / "name " counters(i, ".", symbols("a"))';
        [d.style.content === expected, getComputedStyle(d).content === expected, d.offsetWidth === w].join(' ')
    "#;
    assert_eq!(eval(&e, &mut page, js), "true true true");
}

#[test]
fn generated_content_does_not_paint_the_alternative() {
    let (e, mut page) = load(r#"<!doctype html><style>
        #x::before { content: "X" / "much longer" counter(label); }
        #y::before { content: "X"; }
        #x::before { content: "bad replacement" / close-quote; }
    </style><span id=x></span><span id=y></span>"#);
    let js = r#"
        const x = document.getElementById('x'), y = document.getElementById('y');
        [x.offsetWidth > 0, x.offsetWidth === y.offsetWidth,
         getComputedStyle(x, '::before').content === '"X" / "much longer" counter(label)'].join(' ')
    "#;
    assert_eq!(eval(&e, &mut page, js), "true true true");
}

#[test]
fn generated_content_updates_attributes_and_switches_at_the_midpoint() {
    let (e, mut page) = load(r#"<!doctype html><style>
        #x::before { content: attr(title) / attr(data-info, "fallback") }
    </style><span id=x title="first"></span>"#);
    let js = r#"
        const x = document.getElementById('x');
        const read = () => getComputedStyle(x, '::before').content;
        const old = read();
        x.title = 'next';
        x.setAttribute('data-info', 'second');
        const changed = read();
        const anim = x.animate([{content:'initial'}, {content:'"end"'}], 1000);
        anim.pause();
        anim.currentTime = 490;
        const first = getComputedStyle(x).content;
        anim.currentTime = 500;
        const second = getComputedStyle(x).content;
        [old === '"first" / "fallback"', changed === '"next" / "second"', first === 'normal', second === '"end"'].join(' ')
    "#;
    assert_eq!(eval(&e, &mut page, js), "true true true true");
}

#[test]
fn conic_gradient_positions_retain_angles_percentages_and_color_hints() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = r#"
        const d = document.getElementById('d');
        d.style.backgroundImage = 'conic-gradient(from 1rad, red 0deg, 25%, blue .25turn)';
        d.style.content = 'conic-gradient(red 10%, green calc(30deg + 15deg), blue calc(35% + 15deg))';
        const s = getComputedStyle(d);
        [s.backgroundImage, s.content].join('|')
    "#;
    assert_eq!(
        eval(&e, &mut page, js),
        "conic-gradient(from 57.2958deg, rgb(255, 0, 0) 0deg, 25%, rgb(0, 0, 255) 90deg)|\
         conic-gradient(rgb(255, 0, 0) 10%, rgb(0, 128, 0) 45deg, rgb(0, 0, 255) 141deg)"
    );
}

#[test]
fn generated_image_candidates_preserve_the_specified_list_and_normalize_resolution() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = r#"
        const s = document.getElementById('d').style;
        s.content = 'image-set(url("a") calc(1 * 96dpi), url("b") 2x) / "alt"';
        s.content === 'image-set(url("a") calc(1dppx), url("b") 2x) / "alt"'
    "#;
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn typed_box_lengths_follow_anchor_queries_and_selected_position_fallbacks() {
    let (e, mut page) = load(r#"<!doctype html><style>
      @position-try --side { left:anchor(right); top:41px; width:anchor-size(width); height:18px }
      #cb { position:relative; width:160px; height:100px }
      #source { position:absolute; anchor-name:--a; left:13px; top:15px; width:20px; height:14px }
      #box { position:absolute; position-anchor:--a; left:anchor(right); top:calc(anchor(bottom) + 2px);
             width:anchor-size(--absent width, 25px); height:calc(anchor-size(height) * 2);
             position-try-fallbacks:--side }
    </style><div id=cb><div id=source></div><div id=box></div></div>"#);
    let js = r#"
      const box = document.getElementById('box'), source = document.getElementById('source');
      const map = box.computedStyleMap(), read = () => ['left', 'top', 'inline-size', 'height'].map(p => {
        const v = map.get(p);
        return v instanceof CSSUnitValue ? String(v) : v.constructor.name;
      }).join('/');
      const out = [read()];
      source.style.width = '27px';
      out.push(read());
      box.style.left = '999px';
      out.push(read());
      box.style.left = '10%';
      out.push(read(), getComputedStyle(box).left);
      out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "33px/31px/25px/28px|40px/31px/25px/28px|40px/41px/27px/18px|10%/31px/25px/28px|16px");
}

#[test]
fn explicit_inherit_scales_nested_lengths_but_not_percentages_or_angles() {
    let (e, mut page) = load("<!doctype html><div id=outer><div id=inner></div></div>");
    let js = r#"
      const outer = document.getElementById('outer'), inner = document.getElementById('inner');
      const a = getComputedStyle(outer), b = getComputedStyle(inner), errors = [];
      for (const [prop, value] of [
        ['background-image', 'linear-gradient(10deg, red 4px, green 25%, blue 12px)'],
        ['mask-image', 'radial-gradient(ellipse 20px 10px at 5px 25%, red 3px, black)'],
        ['clip-path', 'inset(5px 25% 7px 10px round 2px)'],
        ['clip-path', 'polygon(1px 5%, 10% 12px, 30px 4px)'],
        ['shape-outside', 'circle(12px at 10% 20px)'],
        ['offset-path', 'inset(10px)'],
        ['offset-distance', 'calc(25% + 15px)'],
        ['offset-anchor', '8px 50%'],
        ['offset-position', '10px 24px'],
        ['text-decoration-inset', '10px'],
        ['animation-range-start', 'entry 7px'],
        ['animation-range-end', '12px'],
        ['view-timeline-inset', '12px 25%']
      ]) {
        outer.style.cssText = 'zoom:2';
        inner.style.cssText = 'zoom:1.5';
        outer.style.setProperty(prop, value);
        inner.style.setProperty(prop, 'inherit');
        const parentValue = a.getPropertyValue(prop), childValue = b.getPropertyValue(prop);
        if (!parentValue.includes('px') || parentValue !== childValue) errors.push(prop + ':' + parentValue + '/' + childValue);
      }
      errors.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "");
}

#[test]
fn computed_registration_numbers_round_at_serialization_only() {
    let (e, mut page) = load(r#"<style>
        @property --n { syntax: '<number>+'; inherits: false; initial-value: 0 }
        @property --z { syntax: '<integer>'; inherits: false; initial-value: 0 }
        @property --fraction { syntax: '<number>'; inherits: false; initial-value: 0 }
        div { --n: calc(24 / 10) calc(1 / 7) 15; --fraction: calc(1 / 7);
              --z: 2147483645; position: relative; z-index: var(--z);
              --plain: 0.123456789; }
        span { z-index: calc(var(--fraction) * 7000000); --fraction: calc(1 / 7) }
        </style><div id=t></div><span id=u></span>"#);
    assert_eq!(eval(&e, &mut page, r#"const s = getComputedStyle(t);
        [s.getPropertyValue('--n'),s.zIndex,getComputedStyle(u).zIndex,s.getPropertyValue('--plain')].join('|')"#),
        "2.4 0.142857 15|2147483645|1000000|0.123456789");
}

#[test]
fn computed_registration_transforms_resolve_relative_lengths() {
    let (e, mut page) = load(r#"<style>
        @property --t { syntax: '<transform-function>'; inherits: false; initial-value: translateX(1px) }
        @property --l { syntax: '<transform-list>'; inherits: false; initial-value: scale(1) }
        div { font-size: 10px; --t: translateX(calc(11em + 10%));
              --l: translate3d(2em, 20%, 3em) perspective(40em) scale(2); }
        </style><div id=t></div>"#);
    assert_eq!(eval(&e, &mut page, r#"const s = getComputedStyle(t);
        [s.getPropertyValue('--t'),s.getPropertyValue('--l')].join('|')"#),
        "translateX(calc(10% + 110px))|translate3d(20px, 20%, 30px) perspective(400px) scale(2)");
}

#[test]
fn canvas_extreme_lightness_does_not_keep_high_chroma() {
    let (e, mut page) = load("<canvas id=t width=3 height=1></canvas>");
    assert_eq!(eval(&e, &mut page, r#"const ctx=t.getContext('2d');
        ['oklch(0.999999999999 0.4 105.5)', 'oklch(0.000000000001 0.4 70)', 'rgb(200 100 50)']
            .forEach((c,x)=>{ctx.fillStyle=c;ctx.fillRect(x,0,1,1)});
        Array.from(ctx.getImageData(0,0,3,1).data).join(',')"#),
        "255,255,255,255,0,0,0,255,200,100,50,255");
}

#[test]
fn list_marker_declarations_preserve_previous_valid_values() {
    let (e, mut page) = load("<ul><li id=t>Text</li></ul>");
    assert_eq!(eval(&e, &mut page, r#"const s = t.style;
        s.listStyle = 'square inside';
        s.listStyleType = 'symbols(numeric "a")';
        s.listStyleImage = 'auto';
        s.listStylePosition = 'inherit none';
        s.listStyle = 'decimal square';
        s.quotes = 'Auto';
        s.quotes = '"a" "b" "c"';
        [s.listStyle,s.listStyleType,s.listStylePosition,s.listStyleImage,s.quotes,
         CSS.supports('list-style-type','symbols("a" fixed)'),CSS.supports('quotes','auto none')].join('|')"#),
        "inside square|square|inside|none|auto|false|false");
}

#[test]
fn list_marker_symbols_and_keywords_round_trip_without_internal_names() {
    let (e, mut page) = load("<ul><li id=t>Text</li></ul>");
    assert_eq!(eval(&e, &mut page, r#"const s = t.style;
        s.listStyle = 'symbols(symbolic "a" "b") inside';
        const a = [s.listStyle, getComputedStyle(t).listStyleType, getComputedStyle(t).listStyle];
        s.listStyleType = 'lower-latin';
        a.push(getComputedStyle(t).listStyleType);
        s.listStyle = 'outside outside';
        a.push(s.listStyle, s.listStyleType, getComputedStyle(t).listStyle);
        s.listStyle = 'inside none none';
        a.push(getComputedStyle(t).listStyle, getComputedStyle(t).listStyleImage);
        a.join('|')"#),
        r#"inside symbols("a" "b")|symbols("a" "b")|inside symbols("a" "b")|lower-latin|outside outside|outside|outside outside|inside none|none"#);
}

#[test]
fn list_marker_images_use_the_computed_gradient_and_resolve_urls() {
    let (e, mut page) = load("<ul><li id=t>Text</li></ul>");
    assert_eq!(eval(&e, &mut page, r#"const s = t.style;
        s.listStyle = 'square linear-gradient(red,blue) inside';
        const a = [s.listStyle,getComputedStyle(t).listStyleImage];
        s.listStyleImage = 'url(mark.png)';
        a.push(getComputedStyle(t).listStyleImage);
        a.join('|')"#),
        r#"inside linear-gradient(red, blue) square|linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))|url("https://example.test/mark.png")"#);
}

#[test]
fn list_marker_animation_switches_images_and_clamps_computed_radii() {
    let (e, mut page) = load("<ul><li id=t style='font-size:40px'>Text</li></ul>");
    assert_eq!(eval(&e, &mut page, r#"const s = t.style;
        s.listStyle = 'disc radial-gradient(circle, #006, #00a 90%, white 100%) inside';
        const a = [s.listStyle];
        s.listStyleImage = 'radial-gradient(circle calc(-0.5em + 10px) at -5px 15px, red, blue)';
        s.listStyleImage = 'radial-gradient(circle -20px, red, blue)';
        a.push(getComputedStyle(t).listStyleImage);
        const anim = t.animate({listStyleImage:['url(first.png)','url(second.png)']}, 1000);
        anim.pause();
        for (const time of [499,500,0]) {
            anim.currentTime = time;
            a.push(getComputedStyle(t).listStyleImage);
        }
        a.join('|')"#),
        concat!(r#"inside radial-gradient(circle, rgb(0, 0, 102), rgb(0, 0, 170) 90%, white 100%)|"#,
            r#"radial-gradient(0px at -5px 15px, rgb(255, 0, 0), rgb(0, 0, 255))|"#,
            r#"url("https://example.test/first.png")|url("https://example.test/second.png")|url("https://example.test/first.png")"#));
}

#[test]
fn list_marker_gradients_use_one_em_even_with_no_text_marker() {
    let (e, mut page) = load(r#"<!doctype html><style>
      html,body { margin: 0 }
      div { display:list-item; margin-left:80px; font:20px/40px monospace;
            list-style: none linear-gradient(blue,blue); }
      .inside { list-style-position:inside }
      </style><div id=a>first</div><div class=inside id=b>second</div>"#);
    let mut canvas = rabbithole_engine::gfx::Canvas::new(800, 600);
    let count = |c: &rabbithole_engine::gfx::Canvas, color: u32| c.data.iter().filter(|p| **p & 0xffffff == color).count();
    e.render(&mut page, &mut canvas, 0.0, 0.0);
    assert_eq!(count(&canvas, 0x0000ff), 800);
    eval(&e, &mut page, r#"
        a.style.listStyleImage = "none";
        b.style.listStyleImage = "radial-gradient(red, red)";
        b.style.fontSize = "24px";
        b.offsetWidth
    "#);
    e.render(&mut page, &mut canvas, 0.0, 0.0);
    assert_eq!(count(&canvas, 0x0000ff), 0);
    assert_eq!(count(&canvas, 0xff0000), 576);
}

#[test]
fn list_marker_images_transition_when_discrete_transitions_are_enabled() {
    let (e, mut page) = load("<ul><li id=t style='transition:list-style-image 10s linear'>Text</li></ul>");
    let js = r#"
        const t = document.getElementById('t');
        t.offsetWidth;
        t.style.listStyleImage = 'url(a.png)';
        const result = [getComputedStyle(t).listStyleImage, t.getAnimations().length];
        t.style.transitionBehavior = 'allow-discrete';
        t.style.listStyleImage = 'url(b.png)';
        t.offsetWidth;
        const tr = t.getAnimations()[0];
        tr.pause();
        for (const time of [4999,5000,0]) {
            tr.currentTime = time;
            result.push(getComputedStyle(t).listStyleImage);
        }
        result.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js),
        r#"url("https://example.test/a.png")|0|url("https://example.test/a.png")|url("https://example.test/b.png")|url("https://example.test/a.png")"#);
}

#[test]
fn light_dark_none_selects_an_image_without_exposing_a_text_marker() {
    let (e, mut page) = load(r#"<!doctype html><ul>
      <li id=a style="color-scheme:light;list-style-image:light-dark(none,linear-gradient(red,red))"></li>
      <li id=b style="color-scheme:dark;list-style-image:light-dark(linear-gradient(red,red),none)"></li>
      <li id=c style="list-style-image:none"></li></ul>"#);
    let js = r#"
        const image = t => getComputedStyle(t).listStyleImage;
        [image(a), image(b), image(c)].join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "image(rgba(0, 0, 0, 0))|image(rgba(0, 0, 0, 0))|none");
}

#[test]
fn used_display_for_buttons_and_replaced_boxes_preserves_the_computed_keyword() {
    let (e, mut page) = load(r#"<!doctype html><style>
      button {display:inline;width:100px;height:40px;padding:0;border:0}
      button span {display:inherit}
      input {display:table-row}
      #box {display:flex}
      </style><button id=b><span id=s>a</span></button><input id=x type=reset>
      <img id=i style="display:table"><div id=box><button id=f>b</button></div>
      <canvas id=c style="display:contents"></canvas><div id=d style="display:contents">x</div>"#);
    let js = r#"
        const display = t => getComputedStyle(t).display;
        const values = [display(b), b.offsetWidth, b.offsetHeight, display(s), display(x), display(i), display(f), display(c), display(d)];
        b.style.display = 'ruby-base';
        values.push(display(b));
        b.style.display = 'inline-block';
        values.push(display(b), display(s));
        x.style.display = 'table-cell';
        values.push(display(x));
        x.style.display = 'inline';
        values.push(display(x));
        values.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "inline|100|40|inline|table-row|table|block|none|contents|ruby-base|inline-block|inline-block|table-cell|inline");
}

#[test]
fn list_attributes_supply_counter_hints_in_cascade_order() {
    let (e, mut page) = load(r#"<!doctype html><ol id=o start="  +10xyz">
        <li id=i value="-5e4">five</li><li id=j value="2">two</li></ol>"#);
    let js = r#"
        const r = () => getComputedStyle(o).counterReset;
        const s = () => getComputedStyle(i).counterSet;
        const values = [r(), s()];
        o.reversed = true;
        values.push(r());
        o.setAttribute('start','x2');
        i.setAttribute('value','+8x');
        values.push(r(),s());
        i.style.counterSet = 'none';
        o.style.counterReset = 'custom 3';
        values.push(r(),s());
        i.removeAttribute('style');
        o.removeAttribute('style');
        i.removeAttribute('value');
        values.push(r(),s());
        values.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js),
        "list-item 9|list-item -5|reversed(list-item) 11|reversed(list-item)|list-item 8|custom 3|none|reversed(list-item)|none");
}

#[test]
fn list_attributes_quirks_marker_position_depends_on_list_ancestry() {
    for (doctype, own) in [("", "inside"), ("<!doctype html>", "outside")] {
        let html = format!("{doctype}<body><li id=i>one<ul id=u><li id=j>two</li></ul></li><ol id=o></ol>");
        let (e, mut page) = load(&html);
        let js = r#"
          const marker = node => getComputedStyle(node).listStylePosition;
          const values = [marker(i), marker(u), marker(j)];
          i.style.listStylePosition = 'outside';
          values.push(marker(i));
          i.style.listStylePosition = 'revert';
          values.push(marker(i));
          o.appendChild(i);
          values.push(marker(i));
          o.style.listStylePosition = 'inside';
          values.push(marker(i), marker(u), marker(j));
          values.join('|')
        "#;
        assert_eq!(eval(&e, &mut page, js),
            format!("{own}|outside|outside|outside|{own}|outside|inside|inside|inside"));
    }
}

#[test]
fn flex_declarations_expand_and_recombine_with_priorities() {
    let (e, mut page) = load("<!doctype html><div id=t></div><style>#t { flex: 7% 8 }</style>");
    let js = r#"
        const s = t.style, rule = document.styleSheets[0].cssRules[0].style;
        const show = d => [d.flex, d.flexGrow, d.flexShrink, d.flexBasis].join(',');
        const out = [show(rule)];
        s.flex = 'none';
        out.push(show(s));
        s.setProperty('flex', '2 3', 'important');
        out.push(show(s), s.getPropertyPriority('flex-basis'));
        s.flexShrink = '4';
        out.push(show(s));
        s.flexGrow = '5';
        s.flexBasis = '10px';
        out.push(s.flex, s.removeProperty('flex'), s.length);
        rule.flex = '0 auto';
        rule.flexBasis = 'content';
        out.push(show(rule), rule.removeProperty('flex'), rule.length);
        out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js),
        "8 1 7%,8,1,7%|0 0 auto,0,0,auto|2 3 0%,2,3,0%|important|,2,4,0%|5 4 10px|5 4 10px|0|0 1 content,0,1,content|0 1 content|0");
}

#[test]
fn flex_declarations_reject_invalid_factors_without_dropping_the_last_value() {
    let (e, mut page) = load("<!doctype html><div id=t style='font-size:40px'></div>");
    let js = r#"
        const s = t.style;
        s.flex = '1';
        const out = [s.flex];
        for (const bad of ['1 2 3', '1 2 calc(0)', 'auto none', '2 auto 1', '-1', 'none 3']) {
          if (CSS.supports('flex', bad)) out.push('supports ' + bad);
          s.flex = bad;
        }
        s.flexGrow = '-3';
        s.flexBasis = '-2px';
        out.push(s.flex);
        s.flex = 'calc(-1) calc(2 + 1) 0';
        out.push(s.flex, getComputedStyle(t).flex);
        s.flexBasis = 'calc(10px - 0.5em)';
        out.push(getComputedStyle(t).flexBasis);
        out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js), "1 1 0%|1 1 0%|calc(-1) calc(3) 0px|0 3 0px|0px");
}

#[test]
fn cssom_descriptors_have_named_accessors_and_check_the_receiver() {
    let (e, mut page) = load("<style>@position-try --right { margin-top: 4px } @counter-style ticks { system: cyclic; symbols: '*' }</style>");
    let out = eval(&e, &mut page, r#"(() => {
        const [pos, counter] = document.styleSheets[0].cssRules;
        for (const [cls, key, receiver] of [
            [CSSPositionTryDescriptors, 'marginTop', pos.style],
            [CSSPositionTryDescriptors, 'margin-top', pos.style],
            [CSSCounterStyleRule, 'symbols', counter],
            [CSSCounterStyleRule, 'additiveSymbols', counter],
            [CSSFontFaceDescriptors, 'fontFamily', null],
        ]) {
            const d = Object.getOwnPropertyDescriptor(cls.prototype, key);
            if (!d || !d.enumerable || !d.configurable) return key + ': descriptor';
            if (d.get.name !== 'get ' + key || d.get.length !== 0 ||
                d.set.name !== 'set ' + key || d.set.length !== 1) return key + ': signature';
            for (const fn of [d.get, d.set]) {
                try { fn.call(document.body.style, '10px'); return key + ': accepted foreign style'; }
                catch (e) { if (!(e instanceof TypeError)) return key + ': wrong error'; }
            }
            if (receiver && key === 'marginTop') d.set.call(receiver, '6px');
            if (receiver && key === 'symbols') d.set.call(receiver, '"x"');
        }
        return [pos.style.marginTop, pos.style['margin-top'], counter.symbols, pos.style.length].join('|');
    })()"#);
    assert_eq!(out, r#"6px|6px|"x"|1"#);
}

#[test]
fn cssom_blocks_share_the_declaration_prototype_and_borrow_methods() {
    let (e, mut page) = load("<style>#a { padding-left: 3px; }</style><div id=a style='margin: 2px'></div><svg id=b></svg>");
    let out = eval(&e, &mut page, r#"(() => {
        const a = document.getElementById('a');
        const rule = document.styleSheets[0].cssRules[0];
        const styles = [a.style, document.getElementById('b').style, rule.style, getComputedStyle(a)];
        const p = CSSStyleDeclaration.prototype;
        for (const [i, s] of styles.entries()) {
            if (Object.getPrototypeOf(s) !== CSSStyleProperties.prototype || s.constructor !== CSSStyleProperties)
                return i + ': prototype';
            if (String(s) !== '[object CSSStyleProperties]') return i + ': ' + String(s);
            for (const k of ['item','getPropertyValue','getPropertyPriority','setProperty','removeProperty']) {
                if (s.hasOwnProperty(k) || s[k] !== p[k]) return i + ': ' + k;
            }
            for (const k of ['parentRule','cssText','length']) {
                const d = Object.getOwnPropertyDescriptor(p,k);
                if (s.hasOwnProperty(k) || !d || d.get.call(s) !== s[k]) return i + ': ' + k;
            }
        }
        const css = Object.getOwnPropertyDescriptor(p,'cssText');
        css.set.call(rule.style, 'color: red; padding-left: 7px;');
        rule.style.setProperty.call(a.style, 'padding-top', '8px');
        if (p.item.call(rule.style, 1) !== 'padding-left' || rule.style.parentRule !== rule) return 'rule';
        if (p.getPropertyValue.call(styles[3], 'padding-left') !== '7px' || styles[3].paddingTop !== '8px') return 'live';
        if (p.removeProperty.call(rule.style, 'color') !== 'red') return 'remove';
        try { css.set.call(styles[3], 'padding-left: 2px'); return 'immutable'; }
        catch (e) { if (e.name !== 'NoModificationAllowedError') return e.name; }
        return 'ok';
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn cssom_blocks_enforce_webidl_receivers_and_required_arguments() {
    let (e, mut page) = load("<style>p { float:left }</style><p></p>");
    let out = eval(&e, &mut page, r#"(() => {
        const p = CSSStyleDeclaration.prototype, b = document.body;
        const fail = f => { try { f(); return false; } catch (e) { return e instanceof TypeError; } };
        for (const k of ['item','getPropertyValue','getPropertyPriority','setProperty','removeProperty']) {
            if (!fail(() => p[k].call(b, 'color', 'red'))) return k + ': node';
            for (const style of [b.style, getComputedStyle(b), document.styleSheets[0].cssRules[0].style])
                if (!fail(() => style[k]())) return k + ': arguments';
        }
        for (const k of ['parentRule','length','cssText']) {
            const d = Object.getOwnPropertyDescriptor(p,k);
            if (!d || !fail(() => d.get.call({})) || !fail(() => d.get.call(b))) return k;
        }
        if (b.hasAttribute('style')) return 'modified receiver';
        b.style.cssFloat = 'right';
        return [b.style.getPropertyValue('float'),b.style[0],b.style.item(-1) === ''].join('|');
    })()"#);
    assert_eq!(out, "right|float|true");
}

#[test]
fn css_page_rules_separate_the_declaration_block_and_margin_children() {
    let (e, mut page) = load(r#"<style>@page :left {
        margin: 1em 2em 3em 4em;
        color: red;
        @bottom-left { content: "@page"; margin: inherit; }
        @sideways { color: red; }
        @top-right junk { color: blue; }
        @media print { p { color: red } }
        @right-middle { font-size: 15px; }
        color: inherit;
        size: a5;
    }</style>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const page = document.styleSheets[0].cssRules[0];
        const list = page.cssRules, s = page.style;
        if (!(s instanceof CSSPageDescriptors) || s.cssFloat !== undefined) return 'descriptors';
        if (s.length !== 6 || s.marginLeft !== '4em' || s.color !== 'inherit' || s.size !== 'a5') return 'declarations:' + s.cssText;
        if (list.length !== 2) return 'children:' + list.length;
        const first = list[0];
        if (first.name !== 'bottom-left' || first.parentRule !== page || first.parentStyleSheet !== page.parentStyleSheet) return 'parent';
        if (!(first.style instanceof CSSStyleProperties) || first.style.marginTop !== 'inherit') return 'margin block';
        if (list[1].name !== 'right-middle' || list[1].style.fontSize !== '15px') return 'second';
        page.style = 'size: landscape; margin: 8px 10px';
        first.style = 'content: "footer"';
        if (page.style !== s || s.marginRight !== '10px' || list.length !== 2) return 'forwards';
        if (!page.cssText.includes('@bottom-left') || !page.cssText.includes('footer')) return page.cssText;
        return 'ok';
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn css_page_rules_validate_margin_names_context_and_insertions() {
    let (e, mut page) = load("<style>@page {}</style>");
    let out = eval(&e, &mut page, r#"(() => {
        const sheet = document.styleSheets[0], page = sheet.cssRules[0];
        page.insertRule('@top-center { content: "Title"; }');
        page.insertRule('@bottom-left-corner { }', 1);
        for (const [where,text] of [[sheet,'@top-left {}'],[page,'@top-middle {}'],[page,'@right-center {}'],
            [page,'@top-left x {}'],[page,'@left-top;'],[page,'div {}'],[page,'@media print {}'],[page,'@page {}']]) {
            try { where.insertRule(text); return 'accepted ' + text; }
            catch (e) { if (e.name !== 'SyntaxError' && e.name !== 'HierarchyRequestError') return e.name; }
        }
        page.deleteRule(0);
        return [page.cssRules.length, page.cssRules[0].name, sheet.cssRules.length].join('|');
    })()"#);
    assert_eq!(out, "1|bottom-left-corner|1");
}

#[test]
fn css_page_rules_and_style_rules_handle_box_shorthands_and_priorities() {
    let (e, mut page) = load("<style>@page { margin-left: 2px; } div { margin: 1px 2px; padding: 3px; }</style>");
    let out = eval(&e, &mut page, r#"(() => {
        const [page, rule] = document.styleSheets[0].cssRules;
        const s = rule.style;
        if (s.marginRight !== '2px' || s.margin !== '1px 2px' || s.paddingBottom !== '3px') return 'expand:' + s.cssText;
        s.setProperty('margin-top', '8px', 'important');
        if (s.margin !== '' || s.getPropertyPriority('margin') !== '') return 'mixed';
        s.setProperty('margin', '3px 4px 3px 4px', 'important');
        if (s.length !== 8 || s.margin !== '3px 4px' || s.getPropertyPriority('margin') !== 'important') return 'combine:' + s.cssText;
        if (s.removeProperty('margin') !== '3px 4px' || s.length !== 4) return 'remove';
        page.style.margin = 'auto';
        if (page.style.marginLeft !== 'auto' || page.style.length !== 4) return 'replace';
        return 'ok';
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn css_page_values_descriptor_context_and_invalid_mutations() {
    let (e, mut page) = load(r#"<style>@page {
        size: landscape JIS-B5; size: 2in 25%; size: 1cm 2cm 3cm;
        page-orientation: rotate-right; page-orientation: 90deg;
      } i { page-orientation: upright; display: inline }
    </style>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const [rule, ordinary] = document.styleSheets[0].cssRules, d = rule.style;
        if (d.size !== 'jis-b5 landscape' || d.pageOrientation !== 'rotate-right') return 'initial:' + d.cssText;
        d.setProperty('size','LETTER portrait','important');
        d.setProperty('size','portrait landscape');
        d.setProperty('page-orientation','schmotate-schmeft');
        if (d.size !== 'letter' || d.pageOrientation !== 'rotate-right' || d.getPropertyPriority('size') !== 'important') return 'update:' + d.cssText;
        d.size = '0 4in';
        d.size = '-1px';
        d.size = 'min-content';
        if (d.size !== '0px 4in') return 'length:' + d.size;
        d.cssText = 'size: 5in 5in; page-orientation: ROTATE-LEFT;';
        if (d.cssText !== 'size: 5in 5in; page-orientation: rotate-left;') return d.cssText;
        ordinary.style.pageOrientation = 'rotate-right';
        document.body.style.pageOrientation = 'rotate-right';
        if (ordinary.style.getPropertyValue('page-orientation') || document.body.style.getPropertyValue('page-orientation')) return 'outside';
        d.removeProperty('page-orientation');
        return d.pageOrientation || 'ok';
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn css_page_values_selectors_use_identifiers_lists_and_page_pseudo_classes() {
    let (e, mut page) = load("<style>@page :hover {} @page note:FIRST:left, invoice {} @page x :right {} @page --letter {}</style>");
    let out = eval(&e, &mut page, r#"(() => {
        const sheet = document.styleSheets[0], list = sheet.cssRules, r = list[0];
        if (list.length !== 2 || r.selectorText !== 'note:first:left, invoice' || list[1].selectorText !== '--letter') return 'initial:' + r.selectorText;
        r.selectorText = 'foo\\,bar:RIGHT, :blank';
        for (const bad of ['-2', '1in', ':visited','x: first',':first :left','1,',',x','a,']) {
            r.selectorText = bad;
            try { sheet.insertRule('@page ' + bad + ' {}'); return 'accepted:' + bad; }
            catch (e) { if (e.name !== 'SyntaxError') return e.name; }
        }
        if (r.selectorText !== 'foo\\,bar:right, :blank') return 'escape:' + r.selectorText;
        r.selectorText = '';
        return r.selectorText || 'ok';
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn css_page_values_page_name_is_case_sensitive_non_inherited_and_accepts_explicit_inherit() {
    let (e, mut page) = load(r#"<section style="page:Invoice"><p></p></section>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const p = document.querySelector('p'), s = getComputedStyle(p);
        if (s.page !== 'auto' || getComputedStyle(p.parentNode).page !== 'Invoice') return 'initial:' + s.page;
        p.style.page = 'inherit';
        if (s.page !== 'Invoice') return 'inherit:' + s.page;
        p.style.page = 'Cover';
        for (const bad of ['123px','default','title page','auto title','page,other']) {
            p.style.page = bad;
            if (CSS.supports('page', bad) || p.style.page !== 'Cover' || s.page !== 'Cover') return 'invalid:' + bad;
        }
        p.style.page = 'AUTO';
        return p.style.page === 'auto' && s.page === 'auto' ? 'ok' : s.page;
    })()"#);
    assert_eq!(out, "ok");
}

#[test]
fn css_page_values_lazy_rules_validate_page_declarations_before_first_read() {
    let (e, mut page) = load("<style>p { page: Invoice; page: auto other; page-orientation: rotate-right } h5 {page-orientation: upright; display:block}</style>");
    let out = eval(&e, &mut page, r#"(() => {
        const [p,h] = document.styleSheets[0].cssRules;
        const text = p.cssText;
        const htext = h.style.cssText;
        if (p.style.page !== 'Invoice' || text !== p.cssText) return 'unstable:' + text;
        return text + '|' + htext;
    })()"#);
    assert_eq!(out, "p { page: Invoice; }|display: block;");
}

#[test]
fn css_corners_computed_shapes_use_parameters_and_logical_edges_follow_writing_mode() {
    let (e, mut page) = load(r#"<div style="corner-shape: bevel squircle square scoop;
        border-radius: 10px 20px 30px 40px / 1% 2% 3% 4%; writing-mode:vertical-rl; direction:rtl"></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = getComputedStyle(d);
        const first = [s.cornerTopLeftShape, s.cornerBlockStartShape, s.cornerStartStartShape, s.borderStartStartRadius, s.borderRadius].join('|');
        d.style.direction = 'ltr';
        d.style.cornerInlineEndShape = 'notch superellipse(0.25)';
        return first + '|' + [s.cornerBottomShape,s.cornerInlineEndShape,s.borderStartStartRadius].join('|');
    })()"#);
    assert_eq!(out, "superellipse(0)|superellipse(infinity) superellipse(2)|superellipse(infinity)|30px 3%|10px 20px 30px 40px / 1% 2% 3% 4%|superellipse(0.25) superellipse(-infinity)|superellipse(-infinity) superellipse(0.25)|20px 2%");
}

#[test]
fn css_corners_single_inherit_keeps_the_other_three_radii_and_shapes() {
    let (e, mut page) = load(r#"<div style="corner-shape: bevel square; border-radius: 12px 24px">
        <p style="corner-shape: scoop; border-radius: 5px;
           corner-top-right-shape: inherit; border-top-right-radius: inherit"></p></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const p = document.querySelector('p'), s = getComputedStyle(p);
        const before = [s.cornerShape,s.borderRadius].join('|');
        p.style.cornerLeftShape = 'inherit';
        p.style.borderBottomLeftRadius = 'initial';
        return before + '|' + [s.cornerShape,s.borderRadius].join('|');
    })()"#);
    assert_eq!(out, "superellipse(-1) superellipse(infinity) superellipse(-1) superellipse(-1)|5px 24px 5px 5px|superellipse(0) superellipse(infinity) superellipse(-1)|5px 24px 5px 0px");
}

#[test]
fn css_corners_interpolate_the_normalized_half_corner() {
    let (e, mut page) = load("<div style='corner-shape:bevel'><p style='corner-shape:square'></p></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('p'), s = getComputedStyle(d);
        const a = d.animate([
            {cornerTopLeftShape:'notch',cornerTopRightShape:'round',cornerBottomLeftShape:'inherit'},
            {cornerTopLeftShape:'square',cornerTopRightShape:'scoop',cornerBottomLeftShape:'square'}
        ], {duration:1000,fill:'both'});
        a.pause();
        a.currentTime = 500;
        const center = [s.cornerTopLeftShape,s.cornerTopRightShape,s.cornerBottomRightShape];
        a.currentTime = 600;
        const parse = v => Math.round(100 * parseFloat(v.slice(13)));
        const part = [parse(s.cornerTopRightShape),parse(s.cornerBottomLeftShape)];
        a.currentTime = 1000;
        return [...center,...part,s.cornerTopLeftShape].join(' ');
    })()"#);
    assert_eq!(out, "superellipse(0) superellipse(0) superellipse(infinity) -18 164 superellipse(infinity)");
}

#[test]
fn css_corners_combine_two_axes_and_reset_omitted_longhands_atomically() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = d.style, cs = getComputedStyle(d);
        s.corner = '8px 12px / 4% 5% bevel scoop';
        const first = [s.corner,s.borderRadius,s.cornerTopRightShape,cs.cornerBottomLeft];
        s.cornerTop = 'bevel 4px square';
        s.cornerTopRight = 'square 1px / 2px';
        const next = [s.cornerTop,cs.borderTopRadius];
        s.cornerBottom = 'squircle';
        s.cornerTopLeft = '6px';
        return [...first,...next,s.borderBottomLeftRadius,s.cornerTopLeftShape,
                CSS.supports('corner', 'notch 0%'), CSS.supports('border-top-radius','-1px')].join('|');
    })()"#);
    assert_eq!(out, "bevel scoop 8px 12px / 4% 5%|8px 12px / 4% 5%|scoop|superellipse(-1) 12px 5%|bevel square 8px 1px / 4% 2px|8px 1px / 4% 2px|0px|round|true|false");
}

#[test]
fn css_corners_flow_relative_sides_in_rules_and_inline_declarations() {
    let (e, mut page) = load(r#"<style>div { writing-mode:vertical-rl; direction:rtl;
        corner-inline-start: 4px 8px / 15% scoop bevel !important; }</style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = document.styleSheets[0].cssRules[0].style;
        const cs = getComputedStyle(d);
        const first = [s.cornerInlineStart,s.getPropertyPriority('corner-inline-start'),
                       s.borderStartStartRadius,s.cornerEndStartShape,cs.cornerBottom];
        s.setProperty('corner-inline-start', '12px 9px / 3px 4px 5px');
        const kept = s.cornerInlineStart;
        s.removeProperty('corner-inline-start');
        d.style.cornerBlockEnd = 'notch 3px 5px';
        return [...first,kept,s.cornerEndStartShape,cs.cornerLeft].join('|');
    })()"#);
    assert_eq!(out, "scoop bevel 4px 8px / 15%|important|4px 15%|bevel|superellipse(0) superellipse(-1) 8px 4px / 15%|scoop bevel 4px 8px / 15%||superellipse(-infinity) 5px 3px");
}

#[test]
fn css_corners_round_trip_priority_and_keep_partial_cascade_order() {
    let (e, mut page) = load("<style>p {corner:bevel 5px}</style><div style='corner: notch 8px'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), r = document.styleSheets[0].cssRules[0].style;
        const s = d.style, cs = getComputedStyle(d);
        s.setProperty('border-bottom-right-radius', '3px', 'important');
        const first = [r.corner,r.cornerBottomLeftShape,s.corner,s.cornerBottomRight,
                       cs.cornerTopLeft,cs.cornerBottomRight];
        s.corner = 'var(--shape)';
        d.style.setProperty('--shape','6px round');
        r.cornerTop = '2px / 11% scoop';
        return [...first,s.corner,cs.corner,r.borderTopLeftRadius,r.cornerTop].join('|');
    })()"#);
    assert_eq!(out, "bevel 5px|bevel|||superellipse(-infinity) 8px|superellipse(-infinity) 3px|var(--shape)|6px|2px 11%|scoop 2px / 11%");
}

#[test]
fn typed_identifiers_decode_css_escapes_inside_one_token() {
    let (e, mut page) = load("<!doctype html><div></div>");
    let got = eval(&e, &mut page, r#"(() => {
        for (const str of ['3\\70x', '3p\\78', '3\\000070x', '3\\70\r\nx', '3\\p\\x']) {
            const n = CSSNumericValue.parse(str);
            if (!(n instanceof CSSUnitValue) || n.value !== 3 || n.unit !== 'px') return 'unit ' + str;
        }
        const calc = CSSNumericValue.parse('\\63 alc(1p\\78  + 2\\70 x)');
        if (!(calc instanceof CSSMathSum) || calc.to('px').value !== 3) return 'math';
        const style = CSSStyleValue.parse('display', 'bl\\6F ck');
        if (!(style instanceof CSSKeywordValue) || style.value !== 'block') return 'keyword';
        for (const [source, expected] of [['a\\,b','a,b'], ['a\\+b','a+b'], ['a\\31 b','a1b'],
                ['a\\1f41d b','a🐝b'], ['a\\0 b','a�b'], ['a\\d800 b','a�b'], ['a\\110000 b','a�b']]) {
            const name = CSSStyleValue.parse('animation-name', source);
            if (!(name instanceof CSSKeywordValue) || name.value !== expected) return source + ' => ' + name;
        }
        const names = CSSStyleValue.parseAll('animation-name', 'a\\,b, c\\(d, e');
        if (names.map(v => v.value).join('|') !== 'a,b|c(d|e') return 'list';
        for (const str of ['1\\\npx', '2p\\\rx', '3\\\fpx', '4p\\', '5\\70  x', 'calc(1p\\78 + 2px)', 'calc(1px+ 2px)', 'calc(1px +(2px))']) {
            try { CSSNumericValue.parse(str); return 'accepted ' + str; }
            catch (err) { if (err.name !== 'SyntaxError') return err.name; }
        }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn typed_keyword_serializes_as_one_identifier_through_cssom() {
    let (e, mut page) = load("<!doctype html><div></div>");
    let got = eval(&e, &mut page, r#"(() => {
        const el = document.querySelector('div'), map = el.attributeStyleMap;
        const key = new CSSKeywordValue('a');
        for (const name of ['a,b', 'a b', 'a+b', 'a(b', '-', '3', '12px', '\\', '--0', '👉']) {
            key.value = name;
            const escaped = CSS.escape(name);
            if (String(key) !== escaped) return 'keyword ' + name;
            map.set('animation-name', key);
            const items = map.getAll('animation-name');
            if (items.length !== 1 || items[0].value !== name) return 'map ' + name + ' => ' + items;
            if (el.style.animationName !== escaped) return 'CSSOM ' + name + ' => ' + el.style.animationName;
        }
        return 'ok';
    })()"#);
    assert_eq!(got, "ok");
}

#[test]
fn css_corners_non_round_edges_exclude_unpainted_points_after_transform() {
    let (e, mut page) = load(r#"<style>body{margin:0}div{width:120px;height:120px;border-radius:50px;
        corner-shape:bevel notch scoop square; background:red;transform:translate(12px,8px)}</style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div');
        const hit = (x,y) => document.elementFromPoint(x+12,y+8) === d;
        const before = [hit(22,22),hit(27,27),hit(80,40),hit(80,80),hit(100,100),hit(1,119)];
        d.style.cornerShape = 'superellipse(2) superellipse(-2)';
        return [...before,hit(9,9),hit(80,40),hit(65,40)].join(' ');
    })()"#);
    assert_eq!(out, "false true false true false true true false true");
}

#[test]
fn css_corners_inset_reference_uses_the_outer_shape_normal() {
    let (e, mut page) = load(r#"<style>body{margin:0}div{box-sizing:border-box;width:200px;height:200px;
        border:10px solid; padding:10px; border-radius:70px; corner-shape:notch; background:red;clip-path:content-box}</style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div');
        const hit = (x,y) => document.elementFromPoint(x,y) === d;
        const tests = [hit(81,81),hit(93,81),hit(100,15),hit(100,25)];
        d.style.cornerShape = 'bevel';
        tests.push(hit(46,46),hit(51,51));
        d.style.cornerShape = 'scoop';
        tests.push(hit(60,60),hit(68,68));
        d.style.clipPath = 'padding-box';
        tests.push(hit(60,60),hit(50,50));
        return tests.join(' ');
    })()"#);
    assert_eq!(out, "false true false true false true false true true false");
}

#[test]
fn css_corners_shape_outside_follows_inset_corners_and_coincident_notches() {
    let (e, mut page) = load(r#"<style>body{margin:0;line-height:0}main{width:260px}
        aside{float:left;box-sizing:border-box;width:200px;height:200px;
          border:10px solid;padding:10px;border-radius:70px;corner-shape:notch;shape-outside:content-box}
        i{display:inline-block;width:40px;height:44px}</style>
        <main><aside></aside><i></i><i></i></main>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const f = document.querySelector('aside'), marker = document.querySelector('i');
        const read = () => Math.round(marker.getBoundingClientRect().x);
        const first = read();
        f.style.cornerShape = 'bevel';
        const second = read();
        f.style.cornerShape = 'scoop';
        const third = read();
        f.style.cssText = 'corner-shape:notch;border-radius:50%;shape-outside:border-box';
        marker.style.height = '100px';
        return [first,Math.abs(second-146)<2,Math.abs(third-121)<2,read()].join(' ');
    })()"#);
    assert_eq!(out, "110 true true 200");
}

#[test]
fn css_corners_polygon_steps_only_exclude_ink_within_the_band() {
    let (e, mut page) = load(r#"<style>body{margin:0;line-height:0}main{width:200px}
        aside{float:left;width:200px;height:120px;
          shape-outside:polygon(0 0,120px 0,120px 40px,80px 40px,80px 80px,160px 80px,160px 120px,0 120px)}
        i{display:inline-block;width:40px;height:40px}</style>
        <main><aside></aside><i></i><br><i></i><br><i></i></main>"#);
    let edges = eval(&e, &mut page, r#"
        Array.from(document.querySelectorAll('i'), el => el.getBoundingClientRect().x).join(' ')
    "#);
    assert_eq!(edges, "120 80 160");
}

#[test]
fn css_random_item_substitutes_a_key_then_only_the_selected_item() {
    let (e, mut page) = load(r#"<div style="--key: fixed calc(1 / 2); --pick: random-item(var(--key), var(--missing), {Arial, serif});
        font-family: var(--pick); margin: random-item(fixed 1, 1px, 3px 4px);
        color: random-item(fixed 0, random-item(fixed 1, blue, red), var(--missing))"></div>"#);
    let result = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = getComputedStyle(d);
        const first = [s.fontFamily,s.marginTop,s.marginRight,s.color];
        d.style.setProperty('--key','fixed 0');
        return [...first,s.fontFamily !== 'Arial, serif'].join('|');
    })()"#);
    assert_eq!(result, "Arial, serif|3px|4px|rgb(255, 0, 0)|true");
}

#[test]
fn css_random_item_checks_list_syntax_before_replacing_a_declaration() {
    let (e, mut page) = load(r#"<div style="font-family: serif"></div>"#);
    let result = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = d.style;
        s.fontFamily = 'random-item(auto, {A, serif} extra)';
        const before = s.fontFamily;
        s.fontFamily = 'random-item(fixed 0, {A, serif},)';
        const css = s.fontFamily;
        const chosen = getComputedStyle(d).fontFamily;
        s.fontFamily = 'random-item(auto)';
        return [before,css,chosen,s.fontFamily === css,
                CSS.supports('color','random-item(, red)'), CSS.supports('color','random-item(auto, red,)')].join('|');
    })()"#);
    assert_eq!(result, "serif|random-item(fixed 0, {A, serif},)|A, serif|true|false|true");
}

#[test]
fn css_random_item_named_draws_match_across_elements_and_style_recalculation() {
    let (e, mut page) = load(r#"<style>div { width: random-item(--card, 10px, 20px, 30px, 40px);
        height: random-item(--card, 10px, 20px, 30px, 40px) }</style><div></div><div></div>"#);
    let result = eval(&e, &mut page, r#"(() => {
        const [a,b] = document.querySelectorAll('div'), s = getComputedStyle(a);
        const w = s.width;
        a.style.backgroundColor = 'green';
        return [['10px','20px','30px','40px'].includes(w),s.width === w,s.height === w,
                getComputedStyle(b).height === w].join(' ');
    })()"#);
    assert_eq!(result, "true true true true");
}

#[test]
fn css_random_numbers_validate_dimensions_and_interpolate_in_canonical_units() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d = document.querySelector('div'), s = d.style, cs = getComputedStyle(d);
        s.width = 'random(fixed 0.5, 0px, 100px, 3px)';
        const first = [s.width, cs.width];
        s.width = 'random(10deg, 20deg)';
        s.height = 'random(fixed calc(2 / 4), 10px, 0.5in)';
        s.opacity = 'calc(random(fixed 1, 0, 100, 25) / 200)';
        s.paddingTop = 'random(fixed 0.99999, 0px, 100px, 33.333px)';
        return [...first,cs.width,cs.height,cs.opacity,cs.paddingTop,
            CSS.supports('width','random(1px, 2px)'), CSS.supports('width','random(1deg, 2px)')].join('|');
    })()"#);
    assert_eq!(out, "calc(51px)|51px|51px|29px|0.5|100px|true|false");
}

#[test]
fn css_random_numbers_and_items_use_the_same_resolved_key_for_different_ranges() {
    let (e, mut page) = load(r#"<style>div {width: random(--shared, 10px, 40px, 10px);
        height: random-item(--shared, 10px, 20px, 30px, 40px)}
        p {padding: random(property-scoped, 10px, 40px, 10px) random(ua-padding, 10px, 40px, 10px)}</style>
        <div></div><p></p><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const [a,b] = document.querySelectorAll('div'), p = document.querySelector('p');
        const s = getComputedStyle(a), w = s.width, ps = getComputedStyle(p);
        a.style.backgroundColor = 'red';
        return [['10px','20px','30px','40px'].includes(w),s.width === w,
          s.height === w,getComputedStyle(b).height === w,ps.paddingTop === ps.paddingRight,
          parseInt(ps.paddingTop) >= 10].join(' ');
    })()"#);
    assert_eq!(out, "true true true true true true");
}

#[test]
fn css_random_index_and_explicit_names_survive_cssom_round_trips() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const s = document.querySelector('div').style;
        s.width = 'random(2 * 4px, 20px)';
        s.height = 'random(element-scoped --h property-index-scoped, 5px, 12%)';
        const first = s.width+'|'+s.height;
        s.cssText = s.cssText;
        const second = s.width+'|'+s.height;
        s.width = 'random(fixed -1, 1px, 2px)';
        s.height = 'random(auto, 2px)';
        return first + '|' + (first === second) + '|' + (s.width+'|'+s.height === second);
    })()"#);
    assert_eq!(out, "random(element-scoped ua-width-1, 8px, 20px)|random(--h element-scoped ua-height-1, 5px, 12%)|true|true");
}

#[test]
fn css_random_untyped_properties_keep_the_draw_until_the_using_declaration() {
    let (e, mut page) = load(r#"<style>body{--gap:random(property-index-scoped, 1px, 30px, 1px)}
        div{padding:var(--gap) var(--gap)}
        p{margin:random(ua-padding-1, 1px, 30px, 1px) random(ua-padding-2, 1px, 30px, 1px)}
        </style><div></div><p></p>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const a=getComputedStyle(document.querySelector('div')), b=getComputedStyle(document.querySelector('p'));
        return [a.getPropertyValue('--gap').trim().startsWith('random('),
          parseFloat(a.paddingTop)>=1,a.paddingTop===b.marginTop,a.paddingRight===b.marginRight,
          a.paddingBottom===a.paddingTop,a.paddingLeft===a.paddingRight].join(' ');
    })()"#);
    assert_eq!(out, "true true true true true true");
}

#[test]
fn css_random_typed_functions_bind_the_cache_key_to_the_result_or_argument() {
    let (e, mut page) = load(r#"<style>
        @function --f() returns <length> { result:random(property-index-scoped, 1px, 900px, 1px); }
        @function --g(--x <length>) { result:var(--x); }
        @function --h() { result:random(property-index-scoped, 1px, 900px, 1px); }
        div{width:--f();height:--g(random(property-index-scoped, 1px, 900px, 1px));margin:--h() --h()}
        p{width:random(ua---f-result-1, 1px, 900px, 1px);height:random(ua---g---x-1, 1px, 900px, 1px);
          padding:random(ua-margin-1, 1px, 900px, 1px) random(ua-margin-2, 1px, 900px, 1px)}
        </style><div></div><p></p>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const a=getComputedStyle(document.querySelector('div')), b=getComputedStyle(document.querySelector('p'));
        return [a.width===b.width,a.height===b.height,a.marginTop===b.paddingTop,
          a.marginRight===b.paddingRight,parseFloat(a.marginRight)>0].join(' ');
    })()"#);
    assert_eq!(out, "true true true true true");
}

#[test]
fn css_random_non_finite_samples_propagate_to_the_enclosing_calculation() {
    let (e, mut page) = load(r#"<style>
        div{scale:calc(10 + random(5, infinity)); width:random(fixed random(1, 2), 10px, 100px)}
        p{scale:calc(10 + random(NaN, 20)); width:random(fixed random(-2, -1), 10px, 100px)}
        </style><div></div><p></p>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const a=getComputedStyle(document.querySelector('div')), b=getComputedStyle(document.querySelector('p'));
        return [a.scale,b.scale,a.width,b.width].join(' ');
    })()"#);
    assert_eq!(out, "0 0 100px 10px");
}

#[test]
fn css_random_percentage_ranges_resolve_at_layout_with_the_original_sample() {
    let (e, mut page) = load(r#"<style>section{width:200px}div{
        width:random(fixed 0.5, 10px, 55%);text-indent:random(fixed 0.5, 10%, 30%);
        flex-basis:random(fixed 0.25, 30%, 80%);translate:random(fixed 0.5, 10%, 90%)}
        </style><section><div></div></section>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=getComputedStyle(d);
        const first=[s.textIndent,s.flexBasis,s.translate,d.getBoundingClientRect().width];
        d.parentElement.style.width='400px';
        return first.concat(d.getBoundingClientRect().width).join('|');
    })()"#);
    assert_eq!(out, "random(fixed 0.5, 10%, 30%)|random(fixed 0.25, 30%, 80%)|random(fixed 0.5, 10%, 90%)|60|115");
}

#[test]
fn css_random_uses_the_receiving_channel_and_relative_length_context() {
    let (e, mut page) = load(r#"<style>div{color:rgb(from blue random(51, 10) random(g + 51, g) random(b, b));
        width:random(fixed 0.5, 1em, 36px);font-size:20px}</style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=getComputedStyle(d);
        const first=[s.color,s.width];
        d.style.fontSize='12px';
        return first.concat(s.width).join('|');
    })()"#);
    assert_eq!(out, "color(srgb 0.2 0.2 1)|28px|24px");
}

#[test]
fn css_random_defaults_and_typed_attributes_use_their_lexical_property() {
    let (e, mut page) = load(r#"<style>
        @function --gap(--x <length>: random(property-index-scoped, 10px, 100px, 1px)) { result:var(--x); }
        div { width:--gap();height:random(ua---gap---x-1, 10px, 100px, 1px);
          margin-top:attr(data-a type(<length>));margin-bottom:random(ua-margin-top, 10px, 100px, 1px) }
        </style><div data-a="attr(data-b type(<length>))" data-b="random(property-scoped, 10px, 100px, 1px)"></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=getComputedStyle(d);
        d.style.webkitAnimationDelay='random(10s, 30s)';
        const delay=s.animationDelay;
        d.style.animationDelay='random(10s, 30s)';
        return [s.width===s.height,parseFloat(s.width)>=10,s.marginTop===s.marginBottom,
          parseFloat(s.marginTop)>=10,parseFloat(delay)>=10,s.animationDelay===delay].join(' ');
    })()"#);
    assert_eq!(out, "true true true true true true");
}

#[test]
fn css_random_escaped_identifiers_and_separate_conditions_preserve_their_keys() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=d.style, cs=getComputedStyle(d);
        s.width='random(--\\{ element-scoped, 0px, 100px, 3px)';
        s.scale='calc(10 + random(infinity, 30))';
        s.setProperty('--example','if(style(random(property-index-scoped, 1, 200) = random(ua---example-1, 1, 200)): yes; else: no) if(style(random(property-index-scoped, 1, 200) = random(ua---example-3, 1, 200)): yes; else: no)');
        return [s.width,isFinite(+cs.scale),+cs.scale>1e6,cs.getPropertyValue('--example')].join('|');
    })()"#);
    assert_eq!(out, r"random(--\{ element-scoped, 0px, 100px, 3px)|true|true|yes yes");
}

#[test]
fn css_registered_font_cycles_unset_only_participants_and_keep_fallbacks() {
    let (e, mut page) = load(r#"<style>
        @property --len {syntax:"<length>";inherits:false;initial-value:3px}
        section{font-size:20px}div{--len:3em;--mid:var(--len);font-size:var(--mid);--x:var(--len,5px);--y:var(--mid,5px)}
        p{--len:1lh;line-height:var(--len)}
        i{--len:2em;font-size:attr(data-a type(*))}
        b{--len:2em;font-size:var(--len);font-size:12px}
        </style><section><div></div><p></p><i data-a="var(--len)"></i><b></b></section>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const s=n=>getComputedStyle(document.querySelector(n)), v=(n,k='--len')=>s(n).getPropertyValue(k).trim();
        return [s('div').fontSize,v('div'),v('div','--x'),v('div','--y'),s('p').lineHeight,v('p'),
            s('i').fontSize,v('i'),s('b').fontSize,v('b')].join('|');
    })()"#);
    assert_eq!(out, "20px|3px|3px|5px|normal|3px|20px|3px|12px|24px");
}

#[test]
fn css_registered_inherited_absolute_and_universal_values_do_not_form_local_cycles() {
    let (e, mut page) = load(r#"<style>
        @property --sz {syntax:"<length>";inherits:true;initial-value:5px}
        @property --all {syntax:"*";inherits:false;initial-value:2px}
        :root{font-size:18px}section{font-size:20px;--sz:3em}
        div{font-size:var(--sz)} p{--sz:2rem;font-size:var(--sz)}
        i{--all:2em;font-size:var(--all)} b{--sz:2em;font-size:var(--sz)}
        </style><section><div></div><p></p><i></i><b></b></section>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const s=n=>getComputedStyle(document.querySelector(n));
        return [s('div').fontSize,s('p').fontSize,s('i').fontSize,s('b').fontSize,s('b').getPropertyValue('--sz')].join('|');
    })()"#);
    assert_eq!(out, "60px|36px|40px|20px|60px");
}

#[test]
fn css_random_keeps_continuous_samples_below_the_exclusive_end() {
    let (e, mut page) = load(r#"<style>
        @property --move{syntax:"<transform-function>";inherits:false;initial-value:translate(1px)}
        div{width:random(fixed random(1,2),10px,100px);height:random(fixed random(1,2),10px,100px,10px);
            --move:translate(random(30%, 10%))}
        </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=d.computedStyleMap(), w=s.get('width').value;
        return [w>99.99 && w<100,s.get('height').value,
            getComputedStyle(d).getPropertyValue('--move').startsWith('translate(random(fixed ')].join(' ');
    })()"#);
    assert_eq!(out, "true 100 true");
}

#[test]
fn css_random_malformed_attribute_types_do_not_split_at_nested_commas() {
    let (e, mut page) = load(r#"<style>
        div{margin-top:attr(data-a type(<length>, <number>), 13px);
            margin-left:attr(data-a type(<length>) 2, 10px);
            margin-right:attr(data-a type(<length>), 20px)}
        </style><div data-a="12px"></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let s=getComputedStyle(document.querySelector('div'));
        return [s.marginTop,s.marginLeft,s.marginRight].join(' ');
    })()"#);
    assert_eq!(out, "0px 0px 12px");
}

#[test]
fn css_registered_font_cycles_only_consider_the_selected_attribute_fallback() {
    let (e, mut page) = load(r#"<style>
        @property --len {syntax:"<length>";inherits:false;initial-value:3px}
        section{font-size:20px}div{--len:3em;font-size:attr(data-a type(<length>),var(--len))}
        </style><section><div data-a="5px"></div></section>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=getComputedStyle(d);
        const read = () => s.fontSize + '/' + s.getPropertyValue('--len');
        const ok = read();
        d.setAttribute('data-a', 'wrong');
        const bad = read();
        d.removeAttribute('data-a');
        return [ok,bad,read()].join(' ');
    })()"#);
    assert_eq!(out, "5px/15px 20px/3px 20px/3px");
}

#[test]
fn css_random_script_keyframes_resolve_functions_in_the_target_scope() {
    let (e, mut page) = load(r#"<style>
        @function --distance() returns <length> { result: 54px }
        </style><div></div><main></main>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let read = el => {
            const a = el.animate([{fontWeight:'100', width:'10px'},
                {fontWeight:'random(300,100)', width:'--distance()'}], {duration:1000,fill:'both'});
            a.pause();
            let s=getComputedStyle(el), result=[];
            for(const t of [0,500,1000,500]) {
                a.currentTime=t;
                result.push(s.fontWeight + '/' + s.width);
            }
            return result.join(' ');
        };
        const root = document.querySelector('main').attachShadow({mode:'open'});
        root.innerHTML='<style>@function --distance() returns <length> { result: 84px }</style><div></div>';
        return read(document.querySelector('div')) + '|' + read(root.querySelector('div'));
    })()"#);
    assert_eq!(out, "100/10px 200/32px 300/54px 200/32px|100/10px 200/47px 300/84px 200/47px");
}

#[test]
fn css_attribute_wide_keywords_reenter_the_cascade_in_origin_and_layer_order() {
    let (e, mut page) = load(r#"<style>
        @layer base, later;
        @layer base{em{margin-left:7px}}
        @layer later{em{margin-left:14px}em{margin-left:attr(data-a type(*))}}
        em{font-style:normal;padding-left:9px}
        em{font-style:attr(data-b type(*));padding-left:attr(data-c type(*))}
        </style><em data-a="revert-layer" data-b="revert" data-c="revert-rule">test</em>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('em'), s=getComputedStyle(d);
        const first = [s.fontStyle,s.marginLeft,s.paddingLeft];
        d.style.fontStyle='attr(missing, revert)';
        d.style.marginLeft='100px';
        return first.concat([s.fontStyle,s.marginLeft]).join(' ');
    })()"#);
    assert_eq!(out, "italic 7px 9px italic 100px");
}

#[test]
fn css_attribute_wide_keywords_obey_custom_property_registration() {
    let (e, mut page) = load(r#"<style>
        @property --x{syntax:"<length>";inherits:false;initial-value:5px}
        @property --y{syntax:"<length>";inherits:true;initial-value:5px}
        main{--x:12px;--y:18px;--plain:20px}
        span{--x:attr(data-a type(*));--y:attr(data-b type(*));--plain:attr(missing, initial)}
        </style><main><span data-a="attr(missing, inherit)" data-b="attr(missing, initial)"></span></main>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('span'), s=getComputedStyle(d);
        const read = () => ['--x','--y','--plain'].map(n=>s.getPropertyValue(n).trim()).join('/');
        const start=read();
        d.style.setProperty('--plain','attr(missing, inherit)');
        return start+' '+read();
    })()"#);
    assert_eq!(out, "12px/5px/ 12px/5px/20px");
}

#[test]
fn css_random_font_weight_preserves_fractional_endpoints_and_half_steps() {
    let (e, mut page) = load(r#"<style>
        section {font-weight:349.75}
        b {font-weight:bolder}
        i {font: 533.25 14px serif}
        </style><section><span></span><i></i><b></b></section><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let w = tag => getComputedStyle(document.querySelector(tag)).fontWeight;
        let d = document.querySelector('div');
        const a = d.animate({fontWeight:['random(135, 120)', '300']},{duration:1000,fill:'both'});
        a.pause();
        a.currentTime=500;
        const half = w('div');
        a.currentTime=1000;
        const whole = w('div');
        a.cancel();
        d.style.fontWeight='233.125';
        const plain=w('div');
        d.style.fontWeight='normal';
        return [w('span'), w('i'), w('b'), half, whole, plain, w('div')].join('|');
    })()"#);
    assert_eq!(out, "349.75|533.25|400|217.5|300|233.125|400");
}

#[test]
fn css_attribute_cycle_uses_the_outer_fallback_only_and_rejects_reentrant_properties() {
    let (e, mut page) = load(r#"<div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=getComputedStyle(d);
        d.setAttribute('data-b','attr(data-c type(*), 4px)');
        d.setAttribute('data-c','attr(data-a type(*), 3px)');
        d.setAttribute('data-n','7');
        const read = (v, value) => {
            d.setAttribute('data-a', v);
            d.style.setProperty('--x', value);
            return s.getPropertyValue('--x').trim();
        };
        const typed = 'attr(data-a type(<length>), 15px)';
        return [read('attr(data-a type(<length>), 12px)', typed),
                read('attr(data-b type(*), 8px)', typed),
                read('attr(data-a type(<length>), 19px)', 'attr(data-a type(<length>))'),
                read('var(--x, 7px)', typed), read('17px', typed),
                read('attr(data-n number)', 'attr(data-a type(*))'),
                read('4px', 'attr(data-a type(*), var(--x))')].join('|');
    })()"#);
    assert_eq!(out, "15px|15px|||17px|7|4px");
}

#[test]
fn css_attribute_cycle_in_if_conditions_poison_the_property_not_unselected_branches() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        d.style.setProperty('--other','var(--choice)');
        const check = condition => {
            d.style.setProperty('--choice','if('+condition+': yes; else: no)');
            return c.getPropertyValue('--choice').trim();
        };
        let values = ['style(--choice)','style(--other)','style(--choice: 3)','style(not (--other: 3))',
            'style(--missing)'].map(check);
        d.style.setProperty('--choice','if(style(--missing):var(--choice); else: final)');
        return values.concat(c.getPropertyValue('--choice').trim()).join('|');
    })()"#);
    assert_eq!(out, "||||no|final");
}

#[test]
fn css_bi_aspect_ratios_keep_both_terms_and_ignore_invalid_writes() {
    let (e, mut page) = load("<style>div{width:160px}</style><div><i style='aspect-ratio:inherit'></i></div>");
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'), s=d.style, c=getComputedStyle(d);
        const values=[c.aspectRatio];
        s.aspectRatio='16/9';
        values.push(s.aspectRatio, c.aspectRatio, c.height,
            getComputedStyle(d.firstElementChild).aspectRatio);
        s.aspectRatio='16 8';
        values.push(c.aspectRatio);
        s.aspectRatio='2 auto';
        values.push(s.aspectRatio,c.aspectRatio,c.height);
        s.aspectRatio='0 / 0';
        values.push(c.aspectRatio, CSS.supports('aspect-ratio','auto 1/2 auto'),CSS.supports('aspect-ratio','1/0'));
        s.aspectRatio='auto';
        values.push(c.aspectRatio);
        return values.join('|');
    })()"#);
    assert_eq!(out, "auto|16 / 9|16 / 9|90px|16 / 9|16 / 9|auto 2 / 1|auto 2 / 1|80px|0 / 0|false|true|auto");
}

#[test]
fn css_bi_computes_slice_width_outset_and_repetition() {
    let (e, mut page) = load(r#"<style>div {font-size:20px; border-image: fill 10 20% / 2 auto 1em / 3 2px round repeat}</style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),s=d.style,c=getComputedStyle(d);
        let result=[c.borderImageSlice,c.borderImageWidth,c.borderImageOutset,c.borderImageRepeat];
        s.borderImageSlice='fill 3 4% 5 4%';
        s.borderImageSlice='20% fill 25%';
        s.borderImageWidth='calc(1em - 40px)';
        s.borderImageOutset='50%';
        result.push(s.borderImageSlice,c.borderImageSlice,c.borderImageWidth,c.borderImageOutset,
            CSS.supports('border-image','12 / / 3 space'),CSS.supports('border-image','1 / auto / auto'));
        return result.join('|');
    })()"#);
    assert_eq!(out, "10 20% fill|2 auto 20px|3 2px|round repeat|3 4% 5 fill|3 4% 5 fill|0px|3 2px|true|false");
}

#[test]
fn css_bi_shorthand_uses_the_same_grammar_on_inline_styles_and_rule_declarations() {
    let (e, mut page) = load("<style>.box{}</style><div class=box></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const check=s=>{
            s.setProperty('border-image','round 10 / / 3','important');
            s.borderImage='20 / auto / -5';
            const a=[s.borderImageSource,s.borderImageSlice,s.borderImageWidth,s.borderImageOutset,
                s.borderImageRepeat,s.getPropertyPriority('border-image'),s.borderImage];
            s.removeProperty('border-image');
            return a.concat([s.borderImageWidth,s.length]).join('|');
        };
        return [check(document.querySelector('div').style),check(document.styleSheets[0].cssRules[0].style)].join(';');
    })()"#);
    let expect="none|10|1|3|round|important|10 / / 3 round||0";
    assert_eq!(out, format!("{expect};{expect}"));
}

#[test]
fn css_bi_animates_slices_widths_and_outsets_as_independent_typed_sides() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'),c=getComputedStyle(d);
        let a=d.animate([
            {borderImageSlice:'10% 12 fill',borderImageWidth:'2 4px',borderImageOutset:'0 0px',borderImageRepeat:'round'},
            {borderImageSlice:'80% 6 fill',borderImageWidth:'3 10px',borderImageOutset:'3 8px',borderImageRepeat:'space'}
        ],{duration:1000,fill:'both'});
        a.pause();
        a.currentTime=500;
        let half=[c.borderImageSlice,c.borderImageWidth,c.borderImageOutset,c.borderImageRepeat];
        a.currentTime=250;
        return half.concat(c.borderImageRepeat,c.borderImageWidth,c.maskBorderWidth).join('|');
    })()"#);
    assert_eq!(out, "45% 9 fill|2.5 7px|1.5 4px|space|round|2.25 5.5px|auto");
}

#[test]
fn css_bi_ratio_animation_uses_logarithms_and_switches_degenerate_values_discretely() {
    let (e, mut page) = load("<div style='width:120px'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'),c=getComputedStyle(d);
        function sample(from,to,ms) {
            let a=d.animate([{aspectRatio:from},{aspectRatio:to}],{duration:1000,fill:'both'});
            a.pause();a.currentTime=ms;
            const both=c.aspectRatio+' '+d.offsetHeight;
            a.cancel();
            return both;
        }
        return [sample('3 / 2','6 / 1',500),sample('auto 1 / 4','auto 4',500),
                sample('0 / 3','1 / 2',350),sample('0 / 3','1 / 2',700),
                sample('auto 3 / 1','2',300)].join('|');
    })()"#);
    assert_eq!(out, "3 / 1 40|auto 1 / 1 120|0 / 3 0|1 / 2 240|auto 3 / 1 40");
}

#[test]
fn css_bi_non_additive_ratios_and_percentage_width_composition() {
    let (e, mut page) = load("<div style='aspect-ratio:2;border-image-width:4%'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('div'),c=getComputedStyle(d);
        const ratio=d.animate([
            {aspectRatio:'1 / 2',composite:'replace'},
            {aspectRatio:'1',composite:'add'}
        ],{duration:1000,fill:'both'});
        ratio.pause(); ratio.currentTime=500;
        const width=d.animate([{borderImageWidth:'4%'},{borderImageWidth:'104%'}],
            {duration:1000,fill:'both',composite:'add',easing:'cubic-bezier(0,-0.5,1,-0.5)'});
        width.pause(); width.currentTime=500;
        return [c.aspectRatio,c.borderImageWidth].join('|');
    })()"#);
    assert_eq!(out, "1 / 1|0%");
}

#[test]
fn css_flex_basis_range_is_shared_by_sizing_cssom_and_animation_endpoints() {
    let (e, mut page) = load("<main style='display:flex;width:200px'><div style='--n:-30px;flex:0 0 calc(var(--n));min-width:0'></div></main>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const sample=()=>c.flexBasis+'/'+d.offsetWidth;
        const initial=sample();
        const a=d.animate({flexBasis:['calc(-40px)','60px']},{duration:1000,fill:'both'});
        a.pause();a.currentTime=500;
        const middle=sample();
        a.cancel();
        const after=sample();
        d.style.flexBasis='calc(50% - 30px)';
        return [initial,middle,after,d.offsetWidth].join('|');
    })()"#);
    assert_eq!(out, "0px/0|30px/30|0px/0|70");
}

#[test]
fn css_flex_stretch_fills_the_margin_box_in_both_axes() {
    let (e, mut page) = load("<main style='display:flex;width:200px;height:120px'><div style='padding:3px;margin:5px'></div></main>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        d.style.flex='0 0 stretch';
        const row=[d.style.flexBasis,c.flexBasis,d.offsetWidth];
        d.parentElement.style.flexDirection='column';
        d.style.flexBasis='stretch';
        return [...row,c.flexBasis,d.offsetHeight,CSS.supports('flex','1 0 stretch')].join('|');
    })()"#);
    assert_eq!(out, "stretch|stretch|190|stretch|110|true");
}

#[test]
fn css_attribute_data_in_custom_functions_is_not_a_resource_reference() {
    let (e, mut page) = load(r##"<style>
        @function --badge() { result:attr(data-badge type(*)); }
        @function --choice(--a:attr(data-badge type(*))) returns <url> { result:var(--a); }
        main{list-style-image:url(#inherited)}
        a{list-style-image:--badge()}
        b{list-style-image:--choice()}
        i{list-style-image:attr(data-badge type(*))}
        strong{list-style-image:url(#authored)}
    </style><main><a data-badge='url(#first)'></a><b data-badge='url("#second")'></b>
        <i data-badge='url(#third)'></i><strong></strong></main>"##);
    let out = eval(&e, &mut page, r##"(() => {
        let c=d=>getComputedStyle(d).listStyleImage, main=document.querySelector('main');
        return [c(main).includes('#inherited'),...Array.from(main.children,d=>c(d)===c(main))].join('/');
    })()"##);
    assert_eq!(out, "true/true/true/true/false");
}

#[test]
fn css_attribute_data_inherited_through_variables_remains_text_only() {
    let (e, mut page) = load(r##"<style>
        @property --label {syntax:"<string>"; inherits:true; initial-value:"initial"}
        main{--label:attr(title);--plain:attr(title);--copy:var(--plain)}
        div{background-image:image-set(var(--copy) 1x)}
        em{background-image:image-set(var(--label) 1x)}
        u{background-image:image-set(attr(title) 1x)}
        i{background-image:image-set("#fixed" 1x)}
        main::before{content:var(--plain)}
    </style><main title='#label'><div></div><em></em><u title='#another'></u><i></i></main>"##);
    let out = eval(&e, &mut page, r##"(() => {
        const main=document.querySelector('main'),c=d=>getComputedStyle(d);
        const snapshot=()=>Array.from(main.children,d=>c(d).backgroundImage==='none').join('/');
        const begin=snapshot(), content=getComputedStyle(main,'::before').content;
        main.style.setProperty('--label','"#label"');
        main.style.setProperty('--plain','"#label"');
        return [begin,content,snapshot()].join('|');
    })()"##);
    assert_eq!(out, r##"true/true/true/false|"#label"|false/false/true/false"##);
}


#[test]
fn css_registered_animation_keeps_attribute_data_text_only_while_a_registered_value_is_sampled() {
    let (e, mut page) = load(r##"<style>
        @property --label {syntax:"<string>";inherits:false;initial-value:"initial"}
        div{--label:attr(data-a type(*));background-image:image-set(var(--label) 1x);
            transition:--label 100s linear allow-discrete}
        </style><div data-a='"#a"'></div>"##);
    let out = eval(&e, &mut page, r##"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const sample=()=>['v',c.getPropertyValue('--label').trim(),c.backgroundImage==='none'].join('/');
        const first=sample();
        d.setAttribute('data-a','"#b"');
        const started=sample();
        const a=d.getAnimations();
        if (a.length!==1) return 'animations '+a.length+' '+started;
        a[0].pause();a[0].currentTime=10000;
        const early=sample();
        a[0].currentTime=90000;
        const late=sample();
        a[0].cancel();
        return [first,started,early,late,sample()].join('|');
    })()"##);
    // The label stays attribute data throughout the transition, before and
    // after the value flips, so it can never be a resource reference.
    assert_eq!(out, r##"v/"#a"/true|v/"#a"/true|v/"#a"/true|v/"#b"/true|v/"#b"/true"##);
}


#[test]
fn css_registered_animation_script_keyframe_var_keeps_attribute_provenance() {
    let (e, mut page) = load(r##"<style>
        @property --label {syntax:"<string>";inherits:false;initial-value:"initial"}
        div{--a:attr(data-a type(*));background-image:image-set(var(--label) 1x)}
        </style><div data-a='"#a"'></div>"##);
    let out = eval(&e, &mut page, r##"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const a=d.animate({'--label':['var(--a)','var(--a)']},{duration:100000});
        a.pause();a.currentTime=50000;
        const during=[c.getPropertyValue('--label').trim(),c.backgroundImage==='none'].join('/');
        a.cancel();
        return ['v',during,c.getPropertyValue('--label').trim(),'end'].join('|');
    })()"##);
    // A keyframe that reads attribute data through var() stays text only.
    assert_eq!(out, r##"v|"#a"/true|"initial"|end"##);
}


#[test]
fn css_registered_animation_samples_numbers_from_keyframes_and_restores_the_underlying_value() {
    let (e, mut page) = load("<div style='--Steps:6;--steps:2'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        CSS.registerProperty({name:'--Steps',syntax:'<number>',inherits:false,initialValue:'4'});
        CSS.registerProperty({name:'--steps',syntax:'<integer>',inherits:false,initialValue:'0'});
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const sample=()=>['--Steps','--steps'].map(k=>c.getPropertyValue(k).trim()).join('/');
        const a=d.animate({'--Steps':['2','9'],'--steps':['-3','0']},{duration:1000,fill:'both'});
        a.pause();
        a.currentTime=500; const atHalf=sample();
        a.currentTime=1000; const atEnd=sample();
        a.cancel();
        return [atHalf,atEnd,sample(),d.style.getPropertyValue('--Steps')].join('|');
    })()"#);
    assert_eq!(out, "5.5/-1|9/0|6/2|6");
}

#[test]
fn css_registered_animation_recomputes_dependent_widths_and_inheritance_across_cancellation() {
    let (e, mut page) = load(r#"<style>
        @property --basis {syntax:"<length>";inherits:true;initial-value:2px}
        @property --local {syntax:"<length>";inherits:false;initial-value:4px}
        main { --basis:11px; --local:7px; width:var(--basis) }
        div { width:calc(var(--basis) + var(--local)) }
        </style><main><div></div></main>"#);
    let out = eval(&e, &mut page, r#"(() => {
        let d=document.querySelector('main'), child=d.firstElementChild, c=getComputedStyle(child);
        let sample=()=>[d.offsetWidth,child.offsetWidth,c.getPropertyValue('--basis'),c.getPropertyValue('--local')].join('/');
        const before=sample();
        const a=d.animate([{'--basis':'20px','--local':'10px'},{'--basis':'60px','--local':'30px'}],{duration:1000,fill:'both'});
        a.pause();
        a.currentTime=500; const half=sample();
        a.currentTime=250; const quarter=sample();
        a.cancel();
        return [before,half,quarter,sample()].join('|');
    })()"#);
    assert_eq!(out, "11/15/11px/4px|40/44/40px/4px|30/34/30px/4px|11/15/11px/4px");
}

#[test]
fn css_registered_animation_transitions_a_case_sensitive_property_with_a_negative_delay() {
    let (e, mut page) = load(r#"<style>
        @property --Data {syntax:"<number>";inherits:false;initial-value:10}
        @property --data {syntax:"<number>";inherits:false;initial-value:8}
        div {width:calc(var(--Data) * 1px)}
        </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const sample=()=>[c.getPropertyValue('--Data'),c.getPropertyValue('--data'),d.offsetWidth].join('/');
        const first=sample();
        d.style.transition='--Data 100s -50s linear';
        d.style.setProperty('--Data','30');
        d.style.setProperty('--data','50');
        const a=d.getAnimations();
        if (a.length!==1) return 'animations '+a.length+' '+sample();
        const t=a[0];t.pause();t.currentTime=0;
        const middle=sample();
        t.currentTime=25000;
        const later=sample(); t.finish();
        return [first,t.transitionProperty,middle,later,sample()].join('|');
    })()"#);
    assert_eq!(out, "10/8/10|--Data|20/50/20|25/50/25|30/50/30");
}

#[test]
fn css_registered_animation_css_keyframes_sample_typed_values_with_important_precedence() {
    let (e, mut page) = load(r#"<style>
        @property --a {syntax:"<angle>";inherits:false;initial-value:1deg}
        @property --b {syntax:"<percentage>";inherits:false;initial-value:5%}
        @property --c {syntax:"<time>";inherits:false;initial-value:1s}
        @keyframes turn {
            from {--a:0deg;--b:5%;--c:2s}
            to {--a:0.5turn;--b:45%;--c:6000ms}
        }
        div {animation:turn 10s -5s linear both paused}
        div.special {--a:12deg !important}
        </style><div></div><div class=special></div>"#);
    let out = eval(&e, &mut page, r#"(() => Array.from(document.querySelectorAll('div'),d=>{
        const s=getComputedStyle(d);
        return ['--a','--b','--c'].map(n=>s.getPropertyValue(n).trim()).join('/');
    }).join('|'))()"#);
    assert_eq!(out, "90deg/25%/4s|12deg/25%/4s");
}

#[test]
fn css_registered_animation_requires_a_typed_before_value_to_transition() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        d.style.cssText='--x:20px;transition:--x 100s -50s linear';
        const take=()=>c.getPropertyValue('--x')+'/'+d.getAnimations().length;
        const before=take();
        CSS.registerProperty({name:'--x',syntax:'<length>',inherits:false,initialValue:'0px'});
        const after=take();
        d.style.setProperty('--x','60px');
        const a=d.getAnimations()[0]; a.pause(); a.currentTime=0;
        return [before,after,take()].join('|');
    })()"#);
    assert_eq!(out, "20px/0|20px/0|40px/1");
}

#[test]
fn css_registered_animation_commits_its_interpolated_value() {
    let (e, mut page) = load(r#"<style>
        @property --Test {syntax:"<length>";inherits:false;initial-value:0px}
        div { width:var(--Test) }
    </style><div style="--Test:1px"></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div');
        const a=d.animate([{'--Test':'15px'},{'--Test':'35px'}], {duration:100,fill:'both'});
        a.pause();a.currentTime=50;
        a.commitStyles(); a.cancel();
        return [d.style.getPropertyValue('--Test'),getComputedStyle(d).getPropertyValue('--Test'),d.offsetWidth].join('/');
    })()"#);
    assert_eq!(out, "25px/25px/25");
}

#[test]
fn css_registered_animation_exposes_css_keyframes_including_implicit_endpoints() {
    let (e, mut page) = load(r#"<style>
        @property --amount {syntax:"<number>";inherits:false;initial-value:2}
        @keyframes grow {50% {--amount:6}}
        div { animation:grow 2s linear paused }
    </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),a=d.getAnimations()[0];
        return a.effect.getKeyframes().map(f=>f.computedOffset+':'+f['--amount']).join('|')
    })()"#);
    assert_eq!(out, "0:2|0.5:6|1:2");
}

#[test]
fn css_registered_animation_retires_a_paused_transition_only_when_unmatched() {
    let (e, mut page) = load(r#"<style>
        @property --a {syntax:"<number>";inherits:false;initial-value:0}
        @property --b {syntax:"<angle>+";inherits:false;initial-value:0deg 10deg}
        div {--a:10}
    </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const info=()=>d.getAnimations().map(a=>a.transitionProperty).join(',');
        let before=c.getPropertyValue('--a');
        d.style.transition='--a 40s -20s linear';
        d.style.setProperty('--a','50');
        let a=d.getAnimations()[0];a.pause();a.currentTime=0;
        const first=info();
        d.style.transitionDuration='0s';
        const second=info();
        d.style.transition='--b 40s -20s linear allow-discrete';
        d.style.setProperty('--b','30deg');
        const third=info();
        return [before,first,second,third,c.getPropertyValue('--a'),c.getPropertyValue('--b')].join('|');
    })()"#);
    assert_eq!(out, "10|--a|--a|--b|50|30deg");
}

#[test]
fn css_registered_animation_holds_css_units_across_zoom_and_dependent_layout() {
    let (e, mut page) = load(r#"<style>
        @property --px {syntax:"<length>";inherits:true;initial-value:0px}
        @property --em {syntax:"<length>";inherits:false;initial-value:0px}
        div {zoom:1.5;font-size:20px;--px:10px;--em:2em;width:var(--px)}
        b {zoom:2;display:block;width:var(--px)}
    </style><div><b></b></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'), child=d.firstElementChild, c=getComputedStyle(d);
        function sample() {
            return [c.getPropertyValue('--px'),c.getPropertyValue('--em'),d.offsetWidth,child.offsetWidth,
                    d.getBoundingClientRect().width,child.getBoundingClientRect().width].join('/');
        }
        let first=sample();
        const a=d.animate([{'--px':'100px','--em':'3em'},{'--px':'200px','--em':'5em'}],1000);
        a.pause();a.currentTime=500;
        const middle=sample();
        a.cancel();
        return [first,middle,sample()].join('|');
    })()"#);
    assert_eq!(out, "10px/40px/10/10/15/30|150px/80px/150/150/225/450|10px/40px/10/10/15/30");
}

#[test]
fn css_registered_animation_distinguishes_none_from_the_initial_transition_property() {
    let (e, mut page) = load("<div style='height: 0px; transition: height 100s -50s linear'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const info=()=>[c.transitionProperty,d.getAnimations().length,c.height].join('/');
        const initial=info();
        d.style.height='100px';
        const tr=d.getAnimations()[0];tr.pause();tr.currentTime=0;
        const running=info();
        d.style.transition='';
        const reset=info();
        d.style.transitionProperty='none';
        const cancel=info();
        d.style.transitionDuration='20s';
        d.style.height='120px';
        const none=info();
        d.style.transition='none';
        return [initial,running,reset,cancel,none,info()].join('|');
    })()"#);
    assert_eq!(out, "height/0/0px|height/1/50px|all/1/50px|none/0/100px|none/0/120px|none/0/120px");
}

#[test]
fn css_registered_animation_transform_lists_interpolate_and_compose_as_functions() {
    let (e, mut page) = load(r#"<style>
        @property --move {syntax:"<transform-list>";inherits:false;initial-value:translateX(10px) scale(2)}
        @property --step {syntax:"<transform-function>";inherits:false;initial-value:translateY(15px)}
        div {transform:var(--move); transform-origin:0 0}
    </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d),sample=()=>[c.getPropertyValue('--move'),c.getPropertyValue('--step'),c.transform].join('/');
        const values={'--move':['translateX(20px) scale(3)','translateX(40px) scale(5)'],
                      '--step':['translateY(10px)','translateY(30px)']};
        const run=(mode,repeat='replace')=>{
            const a=d.animate(values,{duration:1000,iterations:3,composite:mode,iterationComposite:repeat});
            a.pause();a.currentTime=2500;
            const result=sample();
            a.cancel();
            return result;
        };
        return [run('replace'),run('add'),run('replace','accumulate'),sample()].join('|');
    })()"#);
    assert_eq!(out, concat!(
        "translateX(30px) scale(4)/translateY(20px)/matrix(4, 0, 0, 4, 30, 0)|",
        "translateX(10px) scale(2) translateX(30px) scale(4)/translateY(35px)/matrix(8, 0, 0, 8, 70, 0)|",
        "translateX(110px) scale(12)/translateY(80px)/matrix(12, 0, 0, 12, 110, 0)|",
        "translateX(10px) scale(2)/translateY(15px)/matrix(2, 0, 0, 2, 10, 0)"
    ));
}

#[test]
fn css_registered_animation_transform_multipliers_pad_only_a_transform_list() {
    let (e, mut page) = load(r#"<style>
        @property --group {syntax:"<transform-function>+";inherits:false;initial-value:translateX(20px)}
        @property --each {syntax:"<transform-function>#";inherits:false;initial-value:translateX(10px), scale(2)}
    </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const a=d.animate({'--group':['translateX(10px)','translateX(30px) scale(3)'],
                           '--each':['translateX(25%), scale(2)','translateX(75%), scale(4)']},1000);
        a.pause();a.currentTime=500;
        const first=[c.getPropertyValue('--group'),c.getPropertyValue('--each')];
        a.cancel();
        const b=d.animate({'--each':['translateX(10px)','translateX(30px), scale(3)']},1000);
        b.pause();b.currentTime=250;
        first.push(c.getPropertyValue('--each'));b.currentTime=750;
        first.push(c.getPropertyValue('--each'));
        return first.join('|');
    })()"#);
    assert_eq!(out, "translateX(20px) scale(2)|translateX(50%), scale(3)|translateX(10px)|translateX(30px), scale(3)");
}

#[test]
fn css_registered_animation_transform_commits_css_units_and_recomputes_a_changed_base() {
    let (e, mut page) = load(r#"<style>
        @property --t {syntax:"<transform-list> | none";inherits:false;initial-value:none}
        div {font-size:10px;zoom:2}
    </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const a=d.animate({'--t':['translateX(2em)','translateX(4em)']},{duration:1000,composite:'add'});
        a.pause();a.currentTime=500;
        const first=c.getPropertyValue('--t');
        d.style.setProperty('--t','scale(2)');
        const second=c.getPropertyValue('--t');
        a.commitStyles();a.cancel();
        return [first,second,c.getPropertyValue('--t')].join('|');
    })()"#);
    assert_eq!(out, "translateX(30px)|scale(2) translateX(30px)|scale(2) translateX(30px)");
}

#[test]
fn css_registered_animation_accumulates_colors_without_clamping_each_iteration() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        let next=0;
        const run=(syntax,initial,keyframes)=>{
            const name='--acc'+(next++);
            CSS.registerProperty({name,syntax,inherits:false,initialValue:initial});
            const a=d.animate({[name]:keyframes},{duration:1000,iterations:3,iterationComposite:'accumulate'});
            a.pause(); a.currentTime=2500;
            const v=c.getPropertyValue(name); a.cancel(); return v;
        };
        return [run('<color>','black',['rgb(0, 0, 0)','rgb(100, 100, 100)']),
                run('<color>#','black',['rgb(0, 0, 0), rgb(0, 0, 0)','rgb(50, 50, 50), rgb(100, 100, 100)']),
                run('<color>+','black',['rgb(0, 0, 0) rgb(0, 0, 0)','rgb(50, 50, 50) rgb(100, 100, 100)'])].join('|');
    })()"#);
    assert_eq!(out, "rgb(250, 250, 250)|rgb(125, 125, 125), rgb(250, 250, 250)|rgb(125, 125, 125) rgb(250, 250, 250)");
}

#[test]
fn css_registered_animation_replaces_a_discrete_invalid_value_when_stacking_an_additive_transform_list() {
    let (e, mut page) = load("<div></div>");
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        CSS.registerProperty({name:'--tl',syntax:'<transform-list>',inherits:false,initialValue:'translateX(100px) scale(2)'});
        const base=d.animate({'--tl':['var(--invalid, invalid)','var(--invalid, invalid)']},{duration:1000});
        base.pause(); base.currentTime=500;
        const add=d.animate({'--tl':['translateX(200px) scale(3)','translateX(300px) scale(4)']},{duration:1000,composite:'add'});
        add.pause(); add.currentTime=500;
        const stacked=c.getPropertyValue('--tl');
        add.cancel(); base.cancel();
        return [stacked,c.getPropertyValue('--tl')].join('|');
    })()"#);
    assert_eq!(out, "translateX(250px) scale(3.5)|translateX(100px) scale(2)");
}

#[test]
fn css_registered_animation_neutral_keyframe_is_discrete_after_the_midpoint_of_a_css_animation() {
    let (e, mut page) = load(r#"<style>
        @keyframes test {to {--x:to}}
        div {--x:underlying}
        </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        CSS.registerProperty({name:'--x',syntax:'*',inherits:false});
        const d=document.querySelector('div'),c=getComputedStyle(d);
        d.style.animation='test 10s'; d.style.animationDelay='-2.5s';
        const early=c.getPropertyValue('--x').trim();
        d.style.animationDelay='-7.5s';
        const late=c.getPropertyValue('--x').trim();
        d.style.animation='none';
        return [early,late,c.getPropertyValue('--x').trim()].join('|');
    })()"#);
    assert_eq!(out, "underlying|to|underlying");
}

#[test]
fn css_registered_animation_resolves_var_keyframes_against_other_animated_registered_properties() {
    let (e, mut page) = load("<div style='--static:100'></div>");
    let out = eval(&e, &mut page, r#"(() => {
        for (const name of ['--test','--static','--animated'])
            CSS.registerProperty({name,syntax:'<number>',initialValue:'0',inherits:false});
        const d=document.querySelector('div'),c=getComputedStyle(d);
        const animation=d.animate({'--test':['var(--static)','var(--animated)']},100);
        const referenced=d.animate({'--animated':['200','300']},100);
        const out=[];
        for (const [r,t] of [[25,25],[25,75],[75,25],[75,75]]) {
            referenced.currentTime=r; animation.currentTime=t;
            out.push(c.getPropertyValue('--test'));
        }
        return out.join('|');
    })()"#);
    assert_eq!(out, "131.25|193.75|143.75|231.25");
}

#[test]
fn css_animation_applies_a_changed_delay_to_the_running_animation() {
    let (e, mut page) = load(r#"<style>
        @keyframes fade {to {opacity:0.2}}
        div {opacity:1}
        </style><div></div>"#);
    let out = eval(&e, &mut page, r#"(() => {
        const d=document.querySelector('div'),c=getComputedStyle(d);
        d.style.animation='fade 100s'; d.style.animationDelay='-25s';
        const early=+c.opacity;
        d.style.animationDelay='-75s';
        const late=+c.opacity;
        d.style.animationDuration='200s';
        const longer=+c.opacity;
        // A 50s shift on a 100s animation moves the opacity by 0.4.
        return [early-late>0.3,longer>late+0.2,[early,late,longer].join(' ')].join('|');
    })()"#);
    assert!(out.starts_with("true|true|"), "{out}");
}

#[test]
fn sizing_properties_drop_invalid_values_and_keep_computed_percentages() {
    // CSS Sizing 3 grammar: `none` is not a `width`/`min-*` value, `auto` is not a `max-*` value,
    // negative lengths and unitless numbers are invalid, and a zero length serializes with its unit.
    let (e, mut page) = load("<!doctype html><div id=d style='width: 100px; height: 50px'></div>");
    let js = "const d = document.getElementById('d'); const out = [];
        for (const [p, v] of [['width','none'],['width','min-content max-content'],['width','-10%'],['width','60'],['height','none'],
                              ['min-width','none'],['min-height','none'],['min-width','-0.5em'],['max-width','auto'],['max-height','auto'],
                              ['max-width','-10%'],['min-width','available'],['contain-intrinsic-size','legacy'],['contain-intrinsic-size','1px 1px auto'],
                              ['contain-intrinsic-size','auto']]) {
          d.style.cssText = ''; d.style.setProperty(p, v); out.push(d.style.getPropertyValue(p) === '' ? 'ok' : p + ':' + v);
        }
        for (const p of ['width','min-width','max-height']) { d.style.cssText = ''; d.style.setProperty(p, '0'); out.push(d.style.getPropertyValue(p)); }
        d.style.cssText = ''; d.style.setProperty('max-width', 'none'); out.push(d.style.getPropertyValue('max-width'));
        d.style.cssText = ''; d.style.setProperty('contain-intrinsic-size', 'auto 10px 20px'); out.push(d.style.getPropertyValue('contain-intrinsic-size') !== '');
        d.style.cssText = 'min-height: 20%; max-height: calc(10% + 40px); min-width: fit-content(30px)';
        const c = getComputedStyle(d); out.push(c.minHeight, c.maxHeight, c.minWidth);
        out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "ok ok ok ok ok ok ok ok ok ok ok ok ok ok ok 0px 0px 0px none true 20% calc(10% + 40px) fit-content(30px)");
}

#[test]
fn flex_flow_is_a_shorthand_and_flex_keywords_are_validated() {
    // CSS Flexbox 1 §5.1 (`flex-flow`), §5.2 (`flex-wrap`), §5.1 (`flex-direction`)
    // and Compatibility §3 (`-webkit-` aliases).
    let (e, mut page) = load("<!doctype html><div id=t></div><style>#t { flex-flow: wrap column }</style>");
    let js = r#"
        const out = [];
        const s = document.createElement('div').style;
        for (const v of ['column nowrap', 'nowrap column', 'wrap row-reverse', 'nowrap', 'row nowrap', 'wrap', 'row wrap']) {
          s.cssText = '';
          s.flexFlow = v;
          out.push(s.flexFlow + '/' + s.flexDirection + '/' + s.flexWrap);
        }
        for (const bad of ['nowrap row nowrap', 'column wrap column', 'auto']) {
          s.cssText = 'flex-flow: wrap';
          s.flexFlow = bad;
          out.push(s.flexFlow);
        }
        s.cssText = ''; s.flexDirection = 'auto'; out.push('[' + s.flexDirection + ']');
        s.flexWrap = 'nowrap wrap'; out.push('[' + s.flexWrap + ']');
        const a = document.createElement('div').style;
        for (const n of ['-webkit-flex', '-webkit-flex-flow', '-webkit-order', '-webkit-align-self', '-webkit-justify-content']) {
          a.cssText = '';
          a.setProperty(n, 'inherit');
          out.push(a.cssText);
        }
        const rule = document.styleSheets[0].cssRules[0].style;
        out.push(rule.flexFlow + '/' + rule.flexDirection + '/' + rule.flexWrap + '/' + rule.cssText);
        out.join('|')
    "#;
    assert_eq!(eval(&e, &mut page, js),
        "column/column/nowrap|column/column/nowrap|row-reverse wrap/row-reverse/wrap|row/row/nowrap|row/row/nowrap|wrap/row/wrap|wrap/row/wrap|wrap|wrap|wrap|[]|[]|flex: inherit;|flex-flow: inherit;|order: inherit;|align-self: inherit;|justify-content: inherit;|column wrap/column/wrap/flex-flow: column wrap;");
}

#[test]
fn flex_item_svg_with_only_a_ratio_fills_the_space_left_by_its_margins() {
    // CSS Flexbox 1 section 9.2 part E and CSS 2 section 10.3.2: the content
    // size of a replaced item with a ratio but no intrinsic size is the
    // available width less its margins.
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #c { display: flex; width: 150px } #s { margin-right: 50px; flex: 1 0 auto }</style>
        <div id=c><svg id=s viewBox='0 0 200 200'><rect width='100%' height='100%' fill='green'/></svg></div>");
    assert_eq!(eval(&e, &mut page, "const r = s.getBoundingClientRect(); [r.width, r.height].join('x')"), "100x100");
}

#[test]
fn computed_auto_minimum_size_is_a_keyword_only_for_flex_and_grid_items() {
    // CSS Flexbox 1 section 4.5: the resolved `min-width: auto` is `auto` for a
    // flex or grid item (through `display: contents`) and 0px otherwise.
    let (e, mut page) = load("<!doctype html><style>.flex { display: flex } .grid { display: grid } .none { display: none } .contents { display: contents }
        .m { min-width: auto; min-height: auto }</style>
        <div class=flex><div class=m id=a></div></div>
        <div class=none><div class=flex><div class=m id=b></div></div></div>
        <div class=flex><div class=contents><div class=m id=c></div></div></div>
        <div class=flex><div class='m none' id=d></div></div>
        <div class=grid><div class=m id=e></div></div>
        <div><div class=m id=f></div></div>
        <div class=m id=g style='aspect-ratio: auto 0/1'></div><span class=m id=h style='aspect-ratio: 1/1'></span>
        <div class=none><div class=m id=i style='aspect-ratio: 2/1'></div></div>");
    // A box with a non-default `aspect-ratio` keeps `auto` too (csswg-drafts issue 11716), unless it has no box.
    let js = "['a','b','c','d','e','f','g','h','i'].map(id => { const s = getComputedStyle(document.getElementById(id)); return s.minWidth + '/' + s.minHeight }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "auto/auto 0px/0px auto/auto 0px/0px auto/auto 0px/0px auto/auto auto/auto 0px/0px");
}

#[test]
fn self_end_alignment_of_a_vertical_flex_item_follows_its_own_inline_direction() {
    // CSS Box Alignment 3 section 6.1: `self-end` is the item's own inline-end
    // side; in a vertical writing mode with `direction: rtl` that is the top.
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } #c { display: flex; width: 200px; height: 100px }
        #c > div { writing-mode: vertical-lr; align-self: self-end; width: 20px; height: 40px } #a { direction: rtl }</style>
        <div id=c><div id=a></div><div id=b></div></div>");
    assert_eq!(eval(&e, &mut page, "[a, b].map(e => e.getBoundingClientRect().top).join(' ')"), "0 60");
}

fn color_of(e: &Engine, page: &mut Page, ids: &[&str]) -> String {
    let list = ids.iter().map(|i| format!("'{i}'")).collect::<Vec<_>>().join(",");
    eval(e, page, &format!("[{list}].map(i => getComputedStyle(document.getElementById(i)).color).join(' ')"))
}

#[test]
fn style_queries_compare_typed_values_with_range_syntax() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #c { --x: 3; --len: 11px; font-size: 10px; }
        @container style(--x >= 3) { #a { color: rgb(0, 128, 0); } }
        @container style(--len > 3px) { #b { color: rgb(0, 128, 0); } }
        @container style(--len > 3) { #c1 { color: rgb(0, 128, 0); } }
        @container style(1px < --len <= 1.1em) { #d { color: rgb(0, 128, 0); } }
        @container style(5 >= calc(3 + 1)) { #f { color: rgb(0, 128, 0); } }
        @container style(--x + 1 >= --x) { #g { color: rgb(0, 128, 0); } }
        </style><div id=c><i id=a></i><i id=b></i><i id=c1></i><i id=d></i><i id=f></i><i id=g></i></div>",
    );
    let green = "rgb(0, 128, 0)";
    let black = "rgb(0, 0, 0)";
    assert_eq!(color_of(&e, &mut page, &["a", "b", "c1", "d", "f", "g"]), format!("{green} {green} {black} {green} {green} {black}"));
}

#[test]
fn style_queries_resolve_css_wide_keywords_and_unknown_references() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #p { --inherited: baz; }
        #c { --own: x; }
        @container style(--missing: initial) { #a { color: rgb(0, 128, 0); } }
        @container not style(--own: initial) { #b { color: rgb(0, 128, 0); } }
        @container style(--inherited: inherit) { #d { color: rgb(0, 128, 0); } }
        @container style(--own: inherit) { #e { color: rgb(255, 0, 0); } }
        @container not style(--own: var(--unknown)) { #f { color: rgb(0, 128, 0); } }
        @container style(--missing: var(--unknown)) { #g { color: rgb(0, 128, 0); } }
        </style><div id=p><div id=c><i id=a></i><i id=b></i><i id=d></i><i id=e></i><i id=f></i><i id=g></i></div></div>",
    );
    let green = "rgb(0, 128, 0)";
    let black = "rgb(0, 0, 0)";
    assert_eq!(color_of(&e, &mut page, &["a", "b", "d", "e", "f", "g"]), format!("{green} {green} {green} {black} {green} {green}"));
}

#[test]
fn registered_properties_compare_computed_values_in_style_queries() {
    let (e, mut page) = load(
        "<!doctype html><style>
        @property --len { syntax: '<length>'; inherits: false; initial-value: 10px; }
        #w { container-type: inline-size; width: 200px; font-size: 20px; }
        #c1 { --len: 10px; }
        #c2 { width: 100px; --len: 100px; }
        @container style(--len: 0.5em) { #a { color: rgb(0, 128, 0); } }
        @container style(--len: 50cqi) { #b { color: rgb(0, 128, 0); } }
        @container style(--len: initial) { #d { color: rgb(0, 128, 0); } }
        </style><div id=w><div id=c1><i id=a></i></div><div id=c2><i id=b></i></div><div id=c3><i id=d></i></div></div>",
    );
    let green = "rgb(0, 128, 0)";
    assert_eq!(color_of(&e, &mut page, &["a", "b", "d"]), format!("{green} {green} {green}"));
}

#[test]
fn client_size_of_a_plain_inline_box_is_zero() {
    let (e, mut page) = load("<!doctype html><div style='width:300px'><span id=s style='border:1px solid'>text <div id=b style='height:20px'></div></span><img id=i width=30 height=20 style='display:inline'></div>");
    let js = "const r = id => { const x = document.getElementById(id); return x.clientWidth + 'x' + x.clientHeight; }; [r('s'), r('b'), r('i')].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "0x0 300x20 30x20");
}

#[test]
fn grouping_rules_reject_imports_and_trailing_text_and_serialize_declarations() {
    let (e, mut page) = load("<!doctype html><style id=s>@media unsupported {} @supports (padding: 0) { dfn { width:1px; } @supports (width: 0) { br { visibility:hidden; } } }</style>");
    let js = r#"(() => {
        const rules = document.getElementById('s').sheet.cssRules, media = rules[0], sup = rules[1];
        const name = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
        const out = [
            name(() => media.insertRule('@import url(foo.css);', 0)),
            name(() => media.insertRule('p { color: green }', 1)),
            name(() => media.insertRule('@media print {} foo', 0)),
            name(() => media.insertRule('p { color: green } foo', 0)),
            media.cssRules.length,
            sup.cssRules[0].cssText,
            sup.cssRules[1].cssRules[0].cssText,
            ['escape', 'supports'].every((k) => Object.keys(CSS).includes(k)),
            name(() => Object.getOwnPropertyDescriptor(CSSMediaRule.prototype, 'matches').get.call(CSSMediaRule.prototype)),
        ];
        return out.join('|');
    })()"#;
    assert_eq!(eval(&e, &mut page, js), "HierarchyRequestError|IndexSizeError|SyntaxError|SyntaxError|0|dfn { width: 1px; }|br { visibility: hidden; }|true|TypeError");
}

#[test]
fn computed_style_of_a_pseudo_element_without_a_box_follows_the_originating_container() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #target { container-type: inline-size; }
        #target::before, #target::after { color: red; font-size: 0px; }
        @container (width >= 300px) { #target::before, #target::after { color: green; font-size: 10cqw; } }
        </style><div id=outer style='width: 200px'><div id=target></div></div>",
    );
    let js = "const t = document.getElementById('target'); const read = () => ['::before', '::after'].map(p => { const c = getComputedStyle(t, p); return c.color + '/' + c.fontSize; }).join(' '); const a = read(); document.getElementById('outer').style.width = '300px'; a + ' ' + read()";
    assert_eq!(eval(&e, &mut page, js), "rgb(255, 0, 0)/0px rgb(255, 0, 0)/0px rgb(0, 128, 0)/30px rgb(0, 128, 0)/30px");
}

#[test]
fn size_queries_substitute_var_references_from_the_container() {
    let (e, mut page) = load(
        "<!doctype html><style>
        @property --reg { syntax: '<length>'; inherits: false; initial-value: 0px; }
        #c { width: 400px; container-type: inline-size; --plain: 200px; --zero: 0; --word: fail; --reg: 200px; }
        @container (width > var(--plain)) { #a { color: rgb(0, 128, 0); } }
        @container (width > var(--zero)) { #b { color: rgb(0, 128, 0); } }
        @container (width > var(--reg)) { #d { color: rgb(0, 128, 0); } }
        @container (width > var(--unknown, 100px)) { #f { color: rgb(0, 128, 0); } }
        @container (width > var(--unknown)) { #g { color: rgb(0, 128, 0); } }
        @container (width > var(--word)) { #h { color: rgb(0, 128, 0); } }
        </style><div id=c><i id=a></i><i id=b></i><i id=d></i><i id=f></i><i id=g></i><i id=h></i></div>",
    );
    let green = "rgb(0, 128, 0)";
    let black = "rgb(0, 0, 0)";
    assert_eq!(color_of(&e, &mut page, &["a", "b", "d", "f", "g", "h"]), format!("{green} {green} {green} {green} {black} {black}"));
}

#[test]
fn supports_at_rule_condition_serializes_the_at_keyword() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = r#"(() => {
        const text = (c) => { const s = new CSSStyleSheet(); s.replaceSync(`@supports ${c} {}`); return s.cssRules[0].conditionText; };
        return [text('at-rule( @supports)'), text('at-rule(@supports )'), text('at-rule(@--\\31 23)'), text('at-rule(@\\31 23)'), text('at-rule(@a\\ b) and (color: red)')].join('|');
    })()"#;
    assert_eq!(eval(&e, &mut page, js), "at-rule(@supports)|at-rule(@supports)|at-rule(@--123)|at-rule(@\\31 23)|at-rule(@a\\ b) and (color: red)");
}

#[test]
fn a_container_that_becomes_display_none_stops_matching_its_queries() {
    let (e, mut page) = load(
        "<!doctype html><style>
        .container { container-type: size; width: 30px; height: 30px; }
        .none { display: none; }
        @container (width: 30px) { .target { --x: 30; } }
        </style><div class=container id=c><div><div class=target id=t></div></div></div>",
    );
    let js = "const t = document.getElementById('t'); const s = getComputedStyle(t); const a = s.getPropertyValue('--x'); document.getElementById('c').classList.add('none'); const b = s.getPropertyValue('--x'); a + '|' + b";
    assert_eq!(eval(&e, &mut page, js), "30|");
}

#[test]
fn css_animations_resolve_container_units_against_the_container() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #container { container-type: size; width: 200px; height: 200px; }
        @keyframes a { from { top: 20cqw; } to { top: 40cqw; } }
        #t { position: relative; animation: a 10s -5s linear paused; }
        </style><div id=container><div id=t></div></div>",
    );
    let js = "const t = document.getElementById('t'), c = document.getElementById('container'); const a = getComputedStyle(t).top; c.style.width = '300px'; const b = getComputedStyle(t).top; c.style.width = ''; a + ' ' + b + ' ' + getComputedStyle(t).top";
    assert_eq!(eval(&e, &mut page, js), "60px 90px 60px");
}

#[test]
fn style_queries_follow_a_non_inherited_registered_property_of_a_distant_container() {
    let (e, mut page) = load(
        "<!doctype html><style>
        @property --length { syntax: '<length>'; inherits: false; initial-value: 0px; }
        #c { container-name: mine; font-size: 50px; }
        #g { color: red; }
        @container mine style(--length: 200px) { #g { color: green; } }
        </style><div id=c><div><div id=g></div></div></div>",
    );
    let js = "const g = document.getElementById('g'), c = document.getElementById('c'); const a = getComputedStyle(g).color; c.style.setProperty('--length', '4em'); const b = getComputedStyle(g).color; c.style.setProperty('--length', '10px'); a + ' ' + b + ' ' + getComputedStyle(g).color";
    assert_eq!(eval(&e, &mut page, js), "rgb(255, 0, 0) rgb(0, 128, 0) rgb(255, 0, 0)");
}

#[test]
fn a_style_feature_can_hold_when_the_size_container_has_no_box() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #c { container-type: inline-size; display: contents; --foo: bar; }
        @container (width >= 0px) or style(--foo: bar) { #t { color: green; } }
        </style><div id=c><div id=t></div></div>",
    );
    assert_eq!(color_of(&e, &mut page, &["t"]), "rgb(0, 128, 0)");
}

#[test]
fn keyframes_inside_conditional_groups_apply_only_where_the_condition_holds() {
    let (e, mut page) = load(
        "<!doctype html><style>
        #t { width: 100px; height: 100px; background: red; animation: g 4s both; }
        #u { opacity: 1; animation: h 4s both; }
        @media all { @keyframes g { from { background: green; } to { background: green; } } }
        @media not all { @keyframes g { from { background: red; } to { background: red; } } }
        @supports (display: grid) { @keyframes h { from { opacity: 0.5; } to { opacity: 0.5; } } }
        @supports (display: nonsense) { @keyframes h { from { opacity: 0.9; } to { opacity: 0.9; } } }
        </style><div id=t></div><div id=u></div>",
    );
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).backgroundColor + ' ' + getComputedStyle(document.getElementById('u')).opacity"), "rgb(0, 128, 0) 0.5");
}

#[test]
fn a_container_below_a_display_none_ancestor_has_no_box_to_query() {
    let (e, mut page) = load(
        "<!doctype html><style>
        .container { container-type: size; width: 30px; height: 30px; }
        .big { width: 50px; height: 50px; }
        .none { display: none; }
        @container (width: 30px) { .target { --x: 30; } }
        @container (width: 50px) { .target { --x: 50; } }
        </style>
        <div class='container big'><div class=none><div><div class=container id=inner><div class=target id=t></div></div></div></div></div>",
    );
    let js = "getComputedStyle(document.getElementById('inner')).getPropertyValue('--x'); '[' + getComputedStyle(document.getElementById('t')).getPropertyValue('--x') + ']'";
    assert_eq!(eval(&e, &mut page, js), "[]");
}

#[test]
fn a_nested_calc_in_a_border_shorthand_serializes_canonically() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); t.style.border = 'calc(calc(10px)) solid pink'; t.style.border";
    assert_eq!(eval(&e, &mut page, js), "calc(10px) solid pink");
}

#[test]
fn background_position_longhands_with_random_keep_their_draw() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); t.style.setProperty('background-position-x', 'random(10%, 30%)'); t.style.setProperty('background-position-y', 'random(10%, 30%)'); getComputedStyle(t).getPropertyValue('background-position-y').startsWith('random(fixed ') + ' ' + t.style.cssText.includes('background-position-x')";
    assert_eq!(eval(&e, &mut page, js), "true true");
}

#[test]
fn a_calc_size_minimum_size_resolves_like_the_other_sizes() {
    let (e, mut page) = load("<!doctype html><div id=t style='min-width: calc-size(auto, 0px + size); max-height: calc-size(auto, 20px + size * 0)'></div>");
    let js = "const s = getComputedStyle(document.getElementById('t')); s.minWidth + ' ' + s.maxHeight";
    assert_eq!(eval(&e, &mut page, js), "0px 20px");
}

#[test]
fn an_invalid_anchor_size_minimum_resolves_like_unset() {
    let (e, mut page) = load("<!doctype html><div style='position:relative'><div id=t style='position:absolute;min-width:anchor-size(width);min-height:anchor-size(height)'>X</div></div>");
    assert_eq!(eval(&e, &mut page, "const s = getComputedStyle(document.getElementById('t')); s.minWidth + ' ' + s.minHeight"), "0px 0px");
}

#[test]
fn the_winning_position_try_rule_sets_the_minimum_size_that_reads_back() {
    let (e, mut page) = load(
        "<!doctype html><style>
        @position-try --pf { left: 50px; top: 50px; min-width: 1px; min-height: 2px; }
        #cb { position: absolute; width: 400px; height: 400px; }
        #target { position: absolute; left: 99999px; width: 30px; height: 40px; }
        </style><div id=cb><div id=target></div></div>",
    );
    let js = "target.style.positionTryFallbacks = '--pf'; const s = getComputedStyle(target); s.minWidth + ' ' + s.minHeight";
    assert_eq!(eval(&e, &mut page, js), "1px 2px");
}

#[test]
fn client_size_of_an_inline_list_item_is_zero_like_a_plain_inline() {
    let (e, mut page) = load("<!doctype html><div style='position:absolute'><span id=a>Foo</span></div><div style='position:absolute'><span id=b style='display:inline list-item'>Foo</span></div>");
    assert_eq!(eval(&e, &mut page, "[a, b].map(e => e.clientWidth + 'x' + e.clientHeight).join(' ')"), "0x0 0x0");
}

#[test]
fn image_functions_the_style_crate_does_not_render_stay_valid_background_images() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); ['paint(mypaint)', 'paint(mypaint, blue)', 'cross-fade(30% color-mix(in srgb, currentcolor, blue), white)', 'image-set(url(a.png) calc(1dppx * sign(10px)))', '-webkit-image-set(url(a.png) calc(1dppx * sign(10px)))'].map(v => { t.style.backgroundImage = ''; t.style.backgroundImage = v; return t.style.backgroundImage !== ''; }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true true true true true");
    let js = "const t2 = document.getElementById('t'); t2.style.backgroundImage = ''; t2.style.backgroundImage = 'cross-fade(30% color-mix(in srgb, currentcolor, blue), white)'; t2.style.backgroundImage + ' ' + CSS.supports('background-image', 'cross-fade(30% color-mix(in srgb, currentcolor, blue), white)')";
    assert_eq!(eval(&e, &mut page, js), "cross-fade(color-mix(in srgb, currentcolor, blue) 30%, white) true");
    assert_eq!(eval(&e, &mut page, "['paint(mypaint)', 'image-set(url(a.png) calc(1dppx * sign(10px)))', 'cross-fade(101% red, green)'].map(v => CSS.supports('background-image', v)).join(' ')"), "true true false");
    let js = "const u = document.getElementById('t'); u.style.backgroundImage = ''; u.style.backgroundImage = 'foo(bar)'; u.style.backgroundImage === ''";
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn text_box_shorthand_and_text_edge_serialize_canonically() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        for (const v of ['none', 'auto', 'trim-start auto', 'none cap text', 'text alphabetic trim-both', 'cap alphabetic none', 'text text trim-end', 'em', 'cap none alphabetic', 'normal text']) { t.style.cssText = ''; t.style.textBox = v; out.push(t.style.textBox + '=' + t.style.textBoxTrim + '/' + t.style.textBoxEdge); } \
        for (const v of ['text text', 'cap text', 'text alphabetic', 'alphabetic', 'ideographic ideographic', 'text ideographic', 'ideographic text', 'none', 'text cap']) { t.style.textBoxEdge = ''; t.style.textBoxEdge = v; out.push(t.style.textBoxEdge); } \
        out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "normal=none/auto|trim-both=trim-both/auto|trim-start=trim-start/auto|none cap=none/cap|alphabetic=trim-both/alphabetic|none cap alphabetic=none/cap alphabetic|trim-end text=trim-end/text|=/|=/|=/|text|cap|alphabetic|alphabetic|ideographic|text ideographic|ideographic text||"
    );
}

#[test]
fn text_box_properties_are_supported_and_computed() {
    let (e, mut page) = load("<!doctype html><div id=t style='text-box: trim-start cap alphabetic'></div>");
    let js = "const c = getComputedStyle(document.getElementById('t')); ['text-box', 'text-box-trim', 'text-box-edge'].map(p => (p in c) + ':' + c[p]).join('|') + '|' + CSS.supports('text-box-trim: trim-both')";
    assert_eq!(eval(&e, &mut page, js), "true:trim-start cap alphabetic|true:trim-start|true:cap alphabetic|true");
}

#[test]
fn text_box_trim_reaches_the_first_and_last_line_of_nested_blocks() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; font: 20px/60px monospace; } .t { text-box: trim-both text; }</style>\
         <div id=plain><div>x<br>x</div></div>\
         <div id=direct class=t>x<br>x</div>\
         <div id=nested class=t>\n <div>\n  <div>x<br>x</div>\n </div>\n</div>\
         <div id=bordered class=t><div style='border-top: 5px solid'><div>x<br>x</div></div></div>\
         <div id=endonly style='text-box: trim-end text'><div>x<br>x</div></div>\
         <div id=late style='text-box-trim: none'><div>x<br>x</div></div>",
    );
    let js = "const h = id => document.getElementById(id).getBoundingClientRect().height; \
        const plain = h('plain'), direct = h('direct'), nested = h('nested'), bordered = h('bordered'); \
        const trim = plain - direct; \
        document.getElementById('late').style.textBoxTrim = 'trim-both'; document.getElementById('late').offsetHeight; \
        [trim > 0, nested === direct, Math.abs(bordered - (h('endonly') + 5)) < 0.01, Math.abs(h('late') - direct) < 0.01].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true true true true");
}

#[test]
fn baseline_source_picks_the_first_or_last_line_of_an_inline_block() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; font: 20px/20px monospace; }</style>\
         <div><span id=s>x</span><span id=b style='display: inline-block'>a<br>b</span></div>\
         <div><span id=t>x</span><span id=c style='display: inline-block; overflow: hidden'>a<br>b</span></div>",
    );
    let js = "const top = id => document.getElementById(id).getBoundingClientRect().top; \
        const off = (s, b) => Math.round(top(s) - top(b)); \
        const b = document.getElementById('b'), c = document.getElementById('c'); \
        const auto = off('s', 'b'), clipped = off('t', 'c'); const out = [getComputedStyle(b).baselineSource]; \
        const set = v => { b.style.baselineSource = v; return b.style.baselineSource + ':' + (off('s', 'b') - auto); }; \
        out.push(set('first'), set('last'), set('foo'), set('auto')); \
        c.style.baselineSource = 'first'; out.push(off('t', 'c') - clipped); \
        out.join(' ')";
    // (An inline block takes the baseline of its last line, a scroll container
    // one synthesized from its margin box unless `first` or `last` is asked for.)
    let result = eval(&e, &mut page, js);
    let parts: Vec<&str> = result.split(' ').collect();
    assert_eq!(parts[0], "auto");
    // (`foo` is invalid: the value stays `last`.)
    assert!(parts[1].starts_with("first:-") && parts[2] == "last:0" && parts[3] == "last:0" && parts[4] == "auto:0", "{result}");
    assert!(parts[5].starts_with('-'), "{result}");
}

#[test]
fn line_height_and_the_baseline_keyword_properties_reject_invalid_values() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        for (const v of ['auto', '-2', '-10px', '-200%', '2 10px', '200% 3', 'normal', '1.5', '10px', '50%', '0']) { t.style.lineHeight = ''; t.style.lineHeight = v; out.push(t.style.lineHeight); } \
        out.push(CSS.supports('line-height', 'auto'), CSS.supports('line-height', '1.2'), CSS.supports('line-height', 'calc(10% / 10%)')); \
        for (const [p, v] of [['dominantBaseline', 'normal'], ['dominantBaseline', 'hanging'], ['alignmentBaseline', 'hanging'], ['alignmentBaseline', 'first']]) { t.style.cssText = ''; t.style[p] = v; out.push(t.style[p]); } \
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "||||||normal|1.5|10px|50%|0|false|true|true||hanging|hanging|");
}

#[test]
fn marker_ignores_layout_and_list_properties() {
    // CSS Pseudo 4 §2.3: only a few properties apply to ::marker.
    let (e, mut page) = load(
        "<!doctype html><style>li::marker { color: rgb(0, 100, 200); position: absolute; float: right; display: none; list-style: inside url(foo) decimal; letter-spacing: 3px; }</style><ul><li id=t>x</li></ul>",
    );
    let js = "const c = getComputedStyle(document.getElementById('t'), '::marker'); [c.color, c.position, c.float, c.listStyleType, c.listStylePosition, c.letterSpacing].join('|')";
    assert_eq!(eval(&e, &mut page, js), "rgb(0, 100, 200)|static|none|disc|outside|3px");
}

#[test]
fn computed_style_of_an_ill_formed_pseudo_element_is_empty() {
    let (e, mut page) = load(
        "<!doctype html><style>#t::selection { color: lime; background-color: green; }</style><div id=t></div>",
    );
    let js = "const t = document.getElementById('t'); ['::selection', '::selection:', '::selection(foo)', ':::selection'].map(p => { const c = getComputedStyle(t, p); return c.color + '/' + c.getPropertyValue('background-color'); }).join('|')";
    assert_eq!(eval(&e, &mut page, js), "rgb(0, 255, 0)/rgb(0, 128, 0)|/|/|/");
}

#[test]
fn default_anchor_uses_the_scrollable_overflow_area_of_a_scroll_container() {
    // CSS Position 4 (scrollable containing block): a box with a valid default
    // anchor fills the scrollable overflow area, which reaches left or up for
    // reversed flows and right-to-left; one without an anchor keeps the padding box.
    let (e, mut page) = load(r#"<!doctype html><style>
      body { margin:0 }
      .scroller { overflow:hidden; position:relative; width:80px; height:80px; border:3px solid; padding:10px }
      .filler { min-width:180px; min-height:180px }
      .anchor { anchor-name:--a }
      .target { position:absolute; inset:0; place-self:stretch }
      .anchored { position-anchor:--a }
    </style>
    <div class=scroller id=s1><div class=filler><div class=anchor></div></div><div class="target anchored"></div></div>
    <div class=scroller id=s2 style="display:flex;flex-direction:row-reverse"><div class=filler><div class=anchor></div></div><div class="target anchored"></div></div>
    <div class=scroller id=s3 style="direction:rtl"><div class=filler><div class=anchor></div></div><div class="target anchored"></div></div>
    <div class=scroller id=s4><div class=filler><div class=anchor></div></div><div class=target></div></div>"#);
    let js = r#"['s1','s2','s3','s4'].map(id => {
      const s = document.getElementById(id), t = s.querySelector('.target');
      const a = s.getBoundingClientRect(), b = t.getBoundingClientRect();
      return [b.left - a.left - 3, b.top - a.top - 3, b.width, b.height].join(',');
    }).join('|')"#;
    assert_eq!(eval(&e, &mut page, js), "0,0,200,200|-100,0,200,200|-100,0,200,200|0,0,100,100");
}

#[test]
fn baseline_shift_parses_computes_and_shifts_inline_boxes() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; font: 20px/20px monospace; } .b { display: inline-block; width: 20px; height: 20px; } #t { font-size: 40px; }</style>\
         <div id=t></div><div id=l><span id=a class=b></span><span id=s class=b style='baseline-shift: sub'></span><span id=u class=b style='baseline-shift: super'></span>\
         <span id=n class=b style='baseline-shift: -10px'></span><span id=p class=b style='baseline-shift: -100%'></span></div>\
         <div id=m><span id=big class=b style='height: 100px'></span><span id=c class=b style='baseline-shift: center'></span><span id=tp class=b style='baseline-shift: top'></span><span id=bt class=b style='baseline-shift: bottom'></span></div>",
    );
    let js = "const t = document.getElementById('t'); const out = [getComputedStyle(t).baselineShift]; \
        for (const v of ['-10px', '20%', 'calc(10px - 0.5em)', 'sub', 'super', 'bottom', 'center', 'top', '0', '5', '-10px 20%', 'sub super', '20px sub']) { t.style.baselineShift = ''; t.style.baselineShift = v; out.push(getComputedStyle(t).baselineShift); } \
        const top = id => document.getElementById(id).getBoundingClientRect().top; \
        const d = id => Math.round(top(id) - top('a')); \
        out.push(d('s') > 0, d('u') < 0, d('n'), d('p')); \
        const m = document.getElementById('m').getBoundingClientRect(); \
        out.push(Math.abs(top('c') + 10 - (m.top + m.height / 2)) < 0.5, Math.abs(top('tp') - m.top) < 0.5, Math.abs(top('bt') + 20 - m.bottom) < 0.5); \
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "0px|-10px|20%|-10px|sub|super|bottom|center|top|0px|0px|0px|0px|0px|true|true|10|20|true|true|true");
}

#[test]
fn baseline_shift_animates_and_composes_lengths() {
    let (e, mut page) = load("<!doctype html><div id=t style='baseline-shift: 50px'></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        const a = t.animate([{ baselineShift: '100px', composite: 'add' }, { baselineShift: '200px', composite: 'add' }], { duration: 1000, fill: 'both' }); \
        a.pause(); for (const p of [0, 0.5, 1]) { a.currentTime = p * 1000; out.push(getComputedStyle(t).baselineShift); } a.cancel(); \
        const b = t.animate([{ baselineShift: '0px' }, { baselineShift: '40px' }], { duration: 1000, fill: 'both' }); \
        b.pause(); b.currentTime = 250; out.push(getComputedStyle(t).baselineShift); \
        out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "150px 200px 250px 10px");
}

#[test]
fn baseline_shift_validates_values_set_through_cssom() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        for (const v of ['5', '-10px 20%', 'calc(2em + 3ex), 0', 'sub super', '20px sub', '0', 'calc(2em + 3ex)', '20%', 'center']) { t.style.baselineShift = ''; t.style.baselineShift = v; out.push(t.style.baselineShift); } \
        out.push(CSS.supports('baseline-shift', '5'), CSS.supports('baseline-shift', 'top')); \
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "|||||0px|calc(2em + 3ex)|20%|center|false|true");
}

#[test]
fn initial_letter_accepts_drop_and_raise_before_or_after_the_size() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        for (const v of ['drop 1.23', 'raise 1.23', '1.23 drop', 'drop', 'drop 1 2', '1 drop 3', '1 foobar 3', '0.5 drop']) { t.style.initialLetter = ''; t.style.initialLetter = v; out.push(t.style.initialLetter); } \
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "1.23 drop|1.23 raise|1.23 drop|||||");
}

#[test]
fn initial_letter_drops_the_first_letter_over_the_lines_of_text() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } p { margin: 0; width: 400px; display: flow-root; font: 20px/24px sans-serif; } p::first-letter { initial-letter: 3; color: green; }\
         #r::first-letter { initial-letter: 3 1; } #n::first-letter { initial-letter: normal; }</style>\
         <p id=d>A<span id=a>bc</span><br><span id=b>def</span><br><span id=c>ghi</span><br><span id=f>jkl</span><br><span id=g>mno</span></p>\
         <p id=r>A<span id=ra>bc</span></p><p id=n>A<span id=na>bc</span></p>",
    );
    let js = "const r = id => document.getElementById(id).getBoundingClientRect(); \
        const out = [CSS.supports('initial-letter', '3'), CSS.supports('initial-letter', '3 drop'), CSS.supports('initial-letter', 'foo')]; \
        out.push(r('a').left > 20, r('b').left > 20, r('c').left > 20, r('g').left === 0, Math.abs(r('a').left - r('b').left) < 0.5, r('a').top - r('d').top < 10); \
        out.push(r('ra').top - r('r').top > 40, r('na').left < 20, r('na').top - r('n').top < 10); \
        out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true true false true true true true true true true true true");
}

#[test]
fn pseudo_elements_are_anchors_and_anchor_positioned_boxes() {
    // CSS Anchor Positioning 1 §2: a pseudo-element can be an anchor, can be
    // positioned against one, and has its originating element as its implicit
    // anchor.
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } .cb { position: relative; width: 300px; height: 200px; }\
         #named::before { content: ''; display: block; width: 100px; height: 40px; anchor-name: --a; }\
         #by-name { position: absolute; position-anchor: --a; left: anchor(right); top: anchor(bottom); width: 10px; height: 10px; }\
         #origin { margin-left: 50px; width: 100px; height: 60px; }\
         #origin::before { content: ''; position: absolute; position-anchor: auto; left: anchor(right); top: anchor(top); width: 10px; height: 10px; }\
         #origin::after { content: ''; position: absolute; position-area: bottom center; width: 20px; height: 10px; }</style>\
         <div class=cb><div id=named></div><div id=by-name></div></div><div id=origin></div>",
    );
    let js = "const t = document.getElementById('by-name'), o = document.getElementById('origin'); \
        const b = getComputedStyle(o, '::before'); \
        [t.offsetLeft, t.offsetTop, b.left, b.top].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "100 40 150px 200px");
}

#[test]
fn match_parent_uses_the_default_anchor_of_the_parent_box() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } .cb { position: relative; width: 300px; height: 200px; }\
         #a { position: absolute; anchor-name: --a; left: 20px; top: 20px; width: 50px; height: 20px; }\
         #parent { position: fixed; inset: 0; position-anchor: --a; }\
         #probe { position: fixed; position-anchor: match-parent; left: anchor(right, 1px); top: anchor(bottom, 2px); width: 10px; height: 10px; }</style>\
         <div class=cb><div id=a></div><div id=parent><div id=probe></div></div></div>",
    );
    let js = "const p = document.getElementById('probe'); [p.offsetLeft, p.offsetTop].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "70 40");
}

#[test]
fn absolute_boxes_with_crossing_insets_or_fitting_content_place_auto_margins() {
    // CSS Position 3: crossing insets leave a zero-size containing
    // block at the start inset; a box that fits its content (a table, or one
    // `align-self` aligns) still centers with auto margins.
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } .cb { position: relative; width: 20px; height: 20px; }\
         .cb > div { position: absolute; margin: auto; } #a { inset: 12px; width: 18px; height: 18px; }\
         .c { inset: 0; } .c > p { margin: 0; width: 10px; height: 10px; } #b { align-self: start; } #c { display: table; }</style>\
         <div class=cb><div id=a></div></div><div class=cb><div id=b class=c><p></p></div></div><div class=cb><div id=c class=c><p></p></div></div>",
    );
    let js = "['a','b','c'].map(i => { const t = document.getElementById(i); return t.offsetLeft + ',' + t.offsetTop + ',' + t.offsetHeight; }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "12,3,18 0,5,10 5,5,10");
}

#[test]
fn inset_and_anchor_keyword_values_are_validated_and_serialized() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'), out = []; \
        for (const [p, v] of [['top','60'], ['top','10px 20%'], ['left','min-content'], ['inset-block','inherit auto'], ['overlay','browser'], ['inset-inline','0'], ['top','-4px'], ['position-anchor','none'], ['position-visibility','no-overflow anchors-valid']]) { \
          t.style.cssText = ''; t.style.setProperty(p, v); out.push(t.style.getPropertyValue(p)); } out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "|||||0px|-4px|none|anchor-valid no-overflow");
    let js = "const u = document.getElementById('t'); u.style.cssText = ''; ['top','right','bottom'].forEach(p => u.style[p] = '-30px'); \
        u.style.left = '40px'; u.style.insetBlock = '1px 2px'; [u.style.left, u.style.insetBlock].join('|')";
    assert_eq!(eval(&e, &mut page, js), "40px|1px 2px");
}

#[test]
fn a_position_try_option_that_still_fits_is_kept() {
    // CSS Anchor Positioning 1 §5: the last successful option stays while it
    // fits, and when nothing fits.
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } #cb { position: relative; width: 300px; height: 300px; }\
         #a { position: absolute; anchor-name: --a; top: 40px; left: 0; width: 20px; height: 20px; }\
         #t { position: absolute; position-anchor: --a; top: anchor(bottom); left: 0; width: 20px; height: 50px; position-try-fallbacks: --up; }\
         @position-try --up { top: auto; bottom: anchor(top); }</style><div id=cb><div id=a></div><div id=t></div></div>",
    );
    let top = "String(document.getElementById('t').offsetTop)";
    let mut out = vec![eval(&e, &mut page, top)];
    for y in [260, 100, 10, 260, 30] {
        e.tick(&mut page);
        out.push(eval(&e, &mut page, &format!("document.getElementById('a').style.top = '{y}px'; {top}")));
    }
    // (y = 30: the option above no longer fits, the base style does.)
    assert_eq!(out.join(" "), "60 210 50 30 210 50");
    // Without a frame in between, a layout does not count.
    let js = "const a = document.getElementById('a'), t = document.getElementById('t'); a.style.top = '260px'; t.offsetTop; a.style.top = '100px'; String(t.offsetTop)";
    e.tick(&mut page);
    assert_eq!(eval(&e, &mut page, js), "120");
}

#[test]
fn a_ratio_only_image_fills_the_space_between_insets_and_margins() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } div { position: relative; width: 400px; height: 200px; }\
         img { position: absolute; margin: 0 3px; bottom: 0; right: 0; }</style>\
         <div><img id=a src=\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 10'/>\">\
         <img id=b style='left:100px;right:100px' src=\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 10'/>\"></div>",
    );
    let js = "[a.offsetWidth, b.offsetWidth, b.offsetLeft].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "394 194 103");
}

#[test]
fn overconstrained_sticky_insets_give_way_on_the_end_side() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } #s { width: 100px; height: 100px; overflow: auto; position: relative; display: flex; }\
         #s > div { flex: none; width: 200px; height: 80px; } #t { position: sticky; left: 20px; right: 0; }</style>\
         <div id=s><div></div><div id=t></div><div></div></div>",
    );
    let js = "const s = document.getElementById('s'), t = document.getElementById('t'); [0, 160, 220].map(x => { s.scrollLeft = x; return t.offsetLeft; }).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "20 180 240");
}

#[test]
fn initial_letter_is_sized_and_placed_in_vertical_writing_modes() {
    for mode in ["vertical-rl", "vertical-lr", "sideways-rl", "sideways-lr"] {
        let (e, mut page) = load(&format!(
            "<!doctype html><style>p {{ font: 20px/24px monospace; height: 230px; width: 200px; margin: 0; display: flow-root; writing-mode: {mode}; }} p::first-letter {{ initial-letter: 3; }}</style><p id=p>A<span id=a>bc</span><br><span id=b>def</span></p>"
        ));
        // Both lines start past the letter at the inline start (the bottom in
        // `sideways-lr`).
        let edge = if mode == "sideways-lr" { "p.bottom - r.bottom" } else { "r.top - p.top" };
        let js = format!(
            "const p = document.getElementById('p').getBoundingClientRect(); \
             ['a', 'b'].map(id => {{ const r = document.getElementById(id).getClientRects()[0]; return {edge} > 30; }}).join(' ')"
        );
        assert_eq!(eval(&e, &mut page, &js), "true true", "{mode}");
    }
}

#[test]
fn initial_letter_takes_the_indent_and_floats_after_it_clear_it() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } div { font: 20px/24px monospace; width: 400px; display: flow-root; } \
         .l::first-letter { initial-letter: 3; } .f { float: left; width: 50px; height: 50px; } #i { text-indent: 10px; }</style>\
         <div id=i class=l>A<span id=a>bc</span><br><span id=b>def</span></div>\
         <div id=p class=l><span class=f></span><span class=f></span>A<span id=c>bc</span><br>def</div>\
         <div id=q class=l>Abc<br><span class=f id=g></span>def<br>ghi<br>jkl</div>\
         <div id=s class=l>Abc</div><div id=t class=l>W<span id=w>xy</span></div>",
    );
    let js = "const r = id => document.getElementById(id).getBoundingClientRect(); const out = []; \
        out.push(Math.abs(r('a').left - r('b').left) < 0.5); \
        out.push(r('c').top - r('p').top < 10, r('c').left > 100); \
        out.push(r('g').top - r('q').top > 70, r('g').left === 0); \
        out.push(r('w').top - r('s').top > 70, r('w').left < 100); \
        out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true true true true true true true");
}

#[test]
fn vertical_align_is_a_shorthand_of_the_baseline_longhands() {
    let (e, mut page) = load("<!doctype html><style>#t { font-size: 20px; line-height: 40px; baseline-source: first; }</style><div id=t></div>");
    let js = "const t = document.getElementById('t'), out = []; \
        for (const v of ['0', 'baseline super', 'super middle first', 'text-top first 10%', 'first last', 'super 10px', 'none', '5s']) { t.style.verticalAlign = ''; t.style.verticalAlign = v; out.push(t.style.verticalAlign); } \
        for (const v of ['baseline', '20%', 'calc(20% + 10px)', 'calc(5px - 0.5em)', 'text-top last 2px']) { t.style.verticalAlign = v; const c = getComputedStyle(t); out.push(c.verticalAlign + '/' + c.baselineSource); } \
        out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "baseline|super|first middle super|first text-top 10%||||\
         |baseline/auto|20%/auto|calc(20% + 10px)/auto|-5px/auto|last text-top 2px/last"
    );
}

#[test]
fn text_box_trim_applies_to_vertical_lines() {
    let mut out = String::new();
    for (mode, side) in [("vertical-rl", "width"), ("vertical-lr", "width"), ("horizontal-tb", "height")] {
        let (e, mut page) = load(&format!(
            "<!doctype html><style>div {{ font: 20px/3 monospace; writing-mode: {mode}; display: inline-block; }} #t {{ text-box: trim-both text; }}</style><div id=u>a</div><div id=t>a</div>"
        ));
        // The block size: a whole line, and the line without its half-leading.
        let js = format!("const s = id => document.getElementById(id).getBoundingClientRect().{side}; [Math.round(s('u')), s('t') < 30].join(',')");
        out.push_str(&eval(&e, &mut page, &js));
        out.push(' ');
    }
    assert_eq!(out, "60,true 60,true 60,true ");
}

#[test]
fn baseline_source_first_skips_a_legend_and_reaches_a_textarea_line() {
    let (e, mut page) = load(
        "<!doctype html><style>div { font: 20px/20px monospace; } i { display: inline-block; width: 10px; height: 10px; } fieldset, textarea { display: inline-block; margin: 0; }\
         textarea { vertical-align: baseline; height: 100px; line-height: 20px; } fieldset, textarea { baseline-source: first; }</style>\
         <div><i id=a></i><fieldset id=f><legend>l</legend><i id=b></i><br><i></i></fieldset></div>\
         <div><i id=c></i><textarea id=t>x</textarea></div>",
    );
    let js = "const r = id => document.getElementById(id).getBoundingClientRect(); \
        [Math.abs(r('a').bottom - r('b').bottom) < 0.5, r('c').bottom - r('t').top < 30].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "true true");
}

#[test]
fn a_ruby_pair_keeps_the_line_breaking_classes_of_its_base() {
    // No break between an opening parenthesis and the ruby, nor between the
    // ruby and a closing one.
    let (e, mut page) = load(
        "<!doctype html><style>div { font: 20px/40px monospace; width: 1px; }</style>\
         <div id=a>\u{3042}\u{ff08}<ruby>\u{3079}<rt>\u{308b}</ruby>\u{304b}</div><div id=b>\u{3042}<ruby>\u{3079}<rt>\u{308b}</ruby>\u{ff09}\u{304b}</div>",
    );
    let js = "['a', 'b'].map(id => Math.round(document.getElementById(id).offsetHeight / 40)).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "3 3");
}

#[test]
fn ruby_properties_parse_and_compute() {
    let (e, mut page) = load("<!doctype html><div style='ruby-position: under'><span id=t></span></div>");
    let js = "const t = document.getElementById('t'), out = [getComputedStyle(t).rubyPosition, getComputedStyle(t).rubyOverhang, getComputedStyle(t).rubyMerge]; \
        for (const [p, v] of [['rubyOverhang', 'none'], ['rubyOverhang', 'auto spaces'], ['rubyMerge', 'collapse'], ['rubyAlign', 'left'], ['rubyPosition', 'over under'], ['rubyPosition', 'inter-character']]) { t.style[p] = ''; t.style[p] = v; out.push(t.style[p]); } \
        out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "under|auto|separate|spaces|||||inter-character");
}

#[test]
fn relative_inline_boxes_move_the_right_way_in_vertical_lr() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; } div { writing-mode: vertical-lr; font: 20px/40px monospace; width: 100px; } span { position: relative; left: 30px; }</style><div><i id=a>a</i></div><div><span><i id=b>a</i></span></div>",
    );
    let js = "const x = id => document.getElementById(id).getBoundingClientRect().left; Math.round(x('b') - x('a'))";
    assert_eq!(eval(&e, &mut page, js), "30");
}

#[test]
fn multicol_and_fragmentation_specified_values_follow_their_grammars() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const d = document.getElementById('d'); const v = (p, x) => { d.style.cssText = ''; d.style.setProperty(p, x); return d.style.getPropertyValue(p); }; \
        [v('columns', 'auto 10em'), v('columns', '2 10px / auto'), v('columns', '1 0'), v('columns', '/ 100px'), v('column-width', '0'), v('column-width', '30%'), \
         v('column-fill', 'none'), v('column-span', 'none all'), v('break-after', 'none'), v('box-decoration-break', 'slice clone')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "10em|10px 2|0px 1||0px|||||");
}

#[test]
fn animated_rule_widths_snap_and_zero_insets_stay_percentages() {
    let (e, mut page) = load(
        "<!doctype html><style>#t { column-rule: solid; row-rule: solid; animation: a 100s -30s linear paused; } \
         @keyframes a { from { column-rule-width: 3px; row-rule-width: 3px; column-rule-inset-junction-end: 0px } to { column-rule-width: 20px; row-rule-width: 40px; column-rule-inset-junction-end: -40% } } \
         #u { animation: b 100s linear paused; } @keyframes b { from { column-rule-inset-junction-end: 0px } to { column-rule-inset-junction-end: -40% } }</style><div id=t></div><div id=u></div>",
    );
    let js = "const s = getComputedStyle(document.getElementById('t')); [s.columnRuleWidth, s.rowRuleWidth, getComputedStyle(document.getElementById('u')).columnRuleInsetJunctionEnd].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "8px 14px 0%");
}

#[test]
fn offset_sizes_of_a_fragmented_box_span_its_fragments() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0 }</style><div style=\"columns:2; column-gap:0; width:200px; height:70px; column-fill:auto\"><div id=t style=\"width:50px; height:100px\"></div></div>",
    );
    let js = "const t = document.getElementById('t'); [t.offsetLeft, t.offsetTop, t.offsetWidth, t.offsetHeight].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "0 0 150 70");
}

#[test]
fn vertical_align_animations_keep_the_percentage_of_the_line_height() {
    let (e, mut page) = load(
        "<!doctype html><style>div { line-height: 20px } #t { vertical-align: 10px }</style><div><span id=t>a</span><span id=u>b</span></div>",
    );
    let js = "const t = document.getElementById('t'), out = []; \
        const run = (frames, options, times) => { const a = t.animate(frames, Object.assign({duration: 1000, fill: 'both'}, options)); a.pause(); \
            for (const time of times) { a.currentTime = time; out.push(getComputedStyle(t).verticalAlign); } a.cancel(); }; \
        run({verticalAlign: ['40px', '40%']}, {}, [0, 300, 1000]); \
        run({verticalAlign: ['10%', '20%']}, {composite: 'add'}, [0, 1000]); \
        out.push(getComputedStyle(t).verticalAlign); \
        t.style.verticalAlign = '10%'; \
        run({verticalAlign: ['100px', '20%']}, {composite: 'add'}, [0, 500, 1000]); \
        run({verticalAlign: ['super', '40%']}, {}, [0, 1000]); \
        out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "40px|calc(12% + 28px)|40%|calc(10% + 10px)|calc(20% + 10px)|10px|calc(10% + 100px)|calc(20% + 50px)|30%|super|40%"
    );
}

#[test]
fn a_vertical_align_transition_moves_the_box_by_the_percentage() {
    let (e, mut page) = load(
        "<!doctype html><style>body { margin: 0; line-height: 50px } span { display: inline-block; width: 10px; height: 10px }</style><div><span id=r></span><span id=t></span></div>",
    );
    let js = "const t = document.getElementById('t'), r = document.getElementById('r'); \
        const lift = () => Math.round(r.getBoundingClientRect().top - t.getBoundingClientRect().top); \
        const a = t.animate({verticalAlign: ['0px', '40%']}, {duration: 1000, fill: 'both'}); a.pause(); \
        const out = []; for (const time of [500, 1000]) { a.currentTime = time; out.push(lift()); } out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "10|20");
}

#[test]
fn a_failed_env_is_invalid_at_computed_value_time() {
    let (e, mut page) = load(
        "<!doctype html><style>div { background-color: rgb(0, 128, 0); } #a { background-color: env(test); } \
         #b { background-color: ENV( --test ); } #c { background-color: env(test, 10px); } #d { background-color: env(test, blue); }</style>\
         <div id=a></div><div id=b></div><div id=c></div><div id=d></div>",
    );
    let js = "['a', 'b', 'c', 'd'].map(id => getComputedStyle(document.getElementById(id)).backgroundColor).join('|')";
    assert_eq!(eval(&e, &mut page, js), "rgba(0, 0, 0, 0)|rgba(0, 0, 0, 0)|rgba(0, 0, 0, 0)|rgb(0, 0, 255)");
}

#[test]
fn offset_path_takes_urls_fill_rules_and_canonical_shapes() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); const out = []; \
        for (const v of ['url(\"#p\")', 'polygon(evenodd round 1px, 1px 2px, 3px 4px)', 'shape(  nonzero from 0px   0px, line  to 10px 10px )', 'path(evenodd, \"M 0 0 H 1\")']) \
        { t.style.offsetPath = ''; t.style.offsetPath = v; out.push(t.style.offsetPath); } \
        t.style.offsetPath = 'path(\"M 5 6 H 7\")'; out.push(getComputedStyle(t).offsetPath); \
        t.style.offset = 'path(\"M 0 0 H 1\") auto 0rad'; out.push(t.style.offset); out.join('|')";
    assert_eq!(
        eval(&e, &mut page, js),
        "url(\"#p\")|polygon(evenodd round 1px, 1px 2px, 3px 4px)|shape(from 0px 0px, line to 10px 10px)||path(\"M 5 6 H 7\")|path(\"M 0 0 H 1\")"
    );
}

#[test]
fn path_commands_of_different_types_do_not_interpolate() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); \
        const at = (from, to) => { const a = t.animate({offsetPath: [from, to]}, {duration: 100, fill: 'both'}); a.pause(); a.currentTime = 50; const v = getComputedStyle(t).offsetPath; a.cancel(); return v; }; \
        [at('path(\"M 10 0 H 11\")', 'path(\"M 20 0 V 2\")'), at('path(\"M 0 0 H 10\")', 'path(\"M 10 0 H 20\")'), at('inset(10px)', 'inset(20px round 50%)')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "path(\"M 20 0 V 2\")|path(\"M 5 0 H 15\")|inset(15px round 25%)");
}

#[test]
fn if_style_queries_take_wide_keywords_and_failed_values_are_false() {
    let (e, mut page) = load(
        "<!doctype html><style>@property --length { syntax: '<length>'; inherits: false; initial-value: 3px; } \
         #o { --inherited: outer; } #t { --inherited: outer; --x: initial; \
         --a: if(style(--x: initial): yes; else: no); --b: if(style(--inherited: inherit): yes; else: no); \
         --c: if(style(--length: initial): yes; else: no); --d: if(style(not (--x: var(--missing))): yes; else: no); \
         --e: if(media(height <= 999999px): yes; else: no); }</style><div id=o><div id=t></div></div>",
    );
    let js = "const c = getComputedStyle(document.getElementById('t')); ['a', 'b', 'c', 'd', 'e'].map(n => c.getPropertyValue('--' + n).trim()).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "yes yes yes yes yes");
}

#[test]
fn keyframes_count_the_siblings_of_the_animated_element() {
    let (e, mut page) = load(
        "<!doctype html><style>@keyframes a { from { font-weight: calc(100 * sibling-index()) } to { font-weight: 600 } } \
         #t { animation: a 1000s step-end; }</style><div><div></div><div></div><div id=t></div></div>",
    );
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).fontWeight"), "300");
}

#[test]
fn animation_longhands_declared_before_the_names_apply_to_every_name() {
    let (e, mut page) = load(
        "<!doctype html><style>@keyframes a { from, to { width: 40px } } @keyframes b { from, to { height: 30px } } \
         #t { width: 10px; height: 10px; animation-duration: 100s; animation-name: a, b; }</style><div id=t></div>",
    );
    let js = "const c = getComputedStyle(document.getElementById('t')); c.width + ' ' + c.height";
    assert_eq!(eval(&e, &mut page, js), "40px 30px");
}

#[test]
fn an_interpolated_percentage_calc_size_of_an_indefinite_height_is_auto() {
    let (e, mut page) = load("<!doctype html><style>#t::before { content: ''; display: block; height: 100px; }</style><div><div id=t></div></div>");
    let js = "const t = document.getElementById('t'); \
        const a = t.animate({height: ['calc-size(20%, size)', 'calc-size(60%, size)']}, {duration: 100, fill: 'both'}); a.pause(); a.currentTime = 50; getComputedStyle(t).height";
    assert_eq!(eval(&e, &mut page, js), "100px");
}

#[test]
fn custom_properties_are_listed_after_the_standard_ones_in_computed_style() {
    let (e, mut page) = load("<!doctype html><style>:root{--z: 1}</style><div id=t style='--b: 1; --a: 2'></div>");
    let js = "const t = document.getElementById('t'), s = getComputedStyle(t);
        [s[s.length - 3], s.item(s.length - 2), s[s.length - 1], [...t.computedStyleMap().keys()].slice(-3).join(),
         Object.keys(s).includes('--a')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "--a|--b|--z|--a,--b,--z|false");
}

#[test]
fn computed_calc_subtracts_a_negative_length() {
    let (e, mut page) = load("<!doctype html><div id=t style='display:none; width: calc(100% - 16px)'></div>");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(document.getElementById('t')).width"), "calc(100% - 16px)");
}

#[test]
fn offset_rotate_keeps_the_precision_of_its_angle() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t');
        const read = (v) => { t.style.offsetRotate = v; return getComputedStyle(t).offsetRotate; };
        const radians = t.computedStyleMap && (t.style.offsetRotate = '3.14rad', t.computedStyleMap().get('offset-rotate').value);
        [Math.abs(radians - 3.14 * 180 / Math.PI) < 1e-4, read('auto 5turn'), read('calc(90deg - 0.5turn - 300grad)'), read('100grad')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "true|auto 1800deg|-360deg|90deg");
}

#[test]
fn page_break_properties_are_legacy_shorthands_of_break_properties() {
    let (e, mut page) = load("<div id=d></div>");
    let got = eval(&e, &mut page, "const s = d.style; s.pageBreakBefore = 'always'; s.setProperty('page-break-inside', 'avoid');
        const a = [s.cssText, s.pageBreakBefore, getComputedStyle(d).pageBreakBefore];
        s.pageBreakBefore = 'column'; a.push(s.breakBefore); s.breakBefore = 'column'; a.push(s.pageBreakBefore, getComputedStyle(d).pageBreakBefore);
        a.join('|')");
    assert_eq!(got, "break-before: page; break-inside: avoid;|always|always|page||");
}

#[test]
fn columns_shorthand_rejects_values_outside_its_grammar() {
    let (e, mut page) = load("<div id=d></div>");
    let got = eval(&e, &mut page, "const bad = ['none', '10px 20px', '0 0', 'auto auto auto', '/ 100px', 'auto /', 'inherit inherit'];
        const kept = bad.filter(v => { d.style.columns = ''; d.style.columns = v; return d.style.columns !== ''; });
        d.style.columns = '10em 2 / 50px'; kept.join(',') + '|' + d.style.columns + '|' + CSS.supports('columns', 'none')");
    assert_eq!(got, "|10em 2 / 50px|false");
}

#[test]
fn mixed_and_relative_gap_rule_colors_keep_their_color_space() {
    let (e, mut page) = load("<div id=d></div>");
    let got = eval(&e, &mut page, "const c = getComputedStyle(d); d.style.columnRuleColor = 'color-mix(in srgb, red 50%, blue 50%)';
        const a = [c.columnRuleColor]; d.style.rowRuleColor = 'repeat(auto, rgb(from lime r g b))'; a.push(c.rowRuleColor);
        d.style.columnRuleColor = 'red'; a.push(c.columnRuleColor); a.join('|')");
    assert_eq!(got, "color(srgb 0.5 0 0.5)|repeat(auto, color(srgb 0 1 0))|rgb(255, 0, 0)");
}

#[test]
fn anchor_center_sizes_an_orthogonal_box_between_its_insets_and_drops_auto_margins() {
    let (e, mut page) = load(r#"<!doctype html><style>
      .c { position: relative; width: 100px; height: 100px }
      #a { position: absolute; anchor-name: --a; left: 40px; top: 40px; width: 50px; height: 50px }
      #t { position: absolute; position-anchor: --a; writing-mode: vertical-rl; align-self: anchor-center;
           right: anchor(left); top: 20px; width: 20px }
      #t::after { content: 'a a a a a a a a a a a a a a a a a a' }
      #m { position: absolute; position-anchor: --a; justify-self: anchor-center; top: anchor(bottom);
           width: 24px; height: 24px; margin-inline: auto }
    </style><div class=c><div id=a></div><div id=t></div><div id=m></div></div>"#);
    assert_eq!(eval(&e, &mut page, "[t.offsetTop, t.offsetHeight, m.offsetLeft].join()"), "20,80,53");
}

#[test]
fn inline_boxes_anchor_at_their_fragments_and_inside_inline_containing_blocks() {
    let (e, mut page) = load(r#"<!doctype html><style>
      body { font: 10px/1 monospace; margin: 0 }
      .rel { position: relative }
      .t { position: absolute; width: anchor-size(--a width); height: 10px }
      .a { anchor-name: --a }
      #v { writing-mode: vertical-rl; width: 200px; height: 100px; position: relative; font: 20px/1 monospace }
      #vt { position: absolute; position-anchor: --b; left: anchor(right); top: anchor(top); width: 10px; height: 10px }
    </style>
    <div class=rel><span class=rel><span class=rel><span id=t class=t></span><span id=a class=a>12</span></span></span></div>
    <div id=v><div style="width:50px"></div><span id=vb style="anchor-name: --b">A</span><div id=vt></div></div>"#);
    assert_eq!(eval(&e, &mut page, "String(t.offsetWidth > 0 && t.offsetWidth === a.offsetWidth)"), "true");
    // The inline box is as thick as its font, not as its line: it is
    // centred in the second line from the right (130px to 150px).
    let js = "const b = vb.getBoundingClientRect(); [(b.left + b.right) / 2, vt.getBoundingClientRect().left - b.right].join()";
    assert_eq!(eval(&e, &mut page, js), "140,0");
}

#[test]
fn anchors_resolve_inside_an_inline_containing_block() {
    let (e, mut page) = load(r#"<!doctype html><style>
      body { font: 20px/1 monospace; margin: 0 }
      #box { position: relative; border: 10px solid; padding: 5px }
      #a { anchor-name: --a; display: inline-block; width: 10px; height: 10px }
      #t { position: absolute; position-anchor: --a; left: anchor(right); top: anchor(bottom); width: 5px; height: 5px }
    </style><div style="position:relative">XX <span id=box>XX<i id=a></i>XX<i id=t></i></span></div>"#);
    let at = "const r = x => x.getBoundingClientRect(); [r(t).left - r(a).right, r(t).top - r(a).bottom].map(Math.round).join()";
    assert_eq!(eval(&e, &mut page, at), "0,0");
}

#[test]
fn anchored_boxes_follow_a_stuck_anchor() {
    let (e, mut page) = load(r#"<!doctype html><style>
      body { margin: 0 }
      #s { overflow: scroll; height: 100px; width: 100px }
      #h { anchor-name: --h; position: sticky; top: 0; height: 20px }
      #u { position: absolute; position-anchor: --h; left: anchor(left); top: anchor(bottom); width: 10px; height: 10px }
    </style><div id=s><div style="height:50px"></div><div id=h></div><div style="height:300px"></div></div><div id=u></div>"#);
    assert_eq!(eval(&e, &mut page, "s.scrollTop = 200; String(u.getBoundingClientRect().top - h.getBoundingClientRect().bottom)"), "0");
}

#[test]
fn dynamic_range_limit_parses_computes_and_inherits() {
    let (e, mut page) = load("<!doctype html><div id=o style='dynamic-range-limit: standard'><div id=d></div></div>");
    assert_eq!(eval(&e, &mut page, "getComputedStyle(d).dynamicRangeLimit"), "standard");
    let js = "d.style.dynamicRangeLimit = 'dynamic-range-limit-mix(20% dynamic-range-limit-mix(standard 10%, no-limit 30%), standard 80%)'; [d.style.dynamicRangeLimit, getComputedStyle(d).dynamicRangeLimit].join(' / ')";
    assert_eq!(
        eval(&e, &mut page, js),
        "dynamic-range-limit-mix(dynamic-range-limit-mix(standard 10%, no-limit 30%) 20%, standard 80%) / dynamic-range-limit-mix(standard 85%, no-limit 15%)"
    );
    let js = "['hdr', 'dynamic-range-limit-mix(no-limit 1%)', 'dynamic-range-limit-mix(no-limit 0%, standard 0%)', 'dynamic-range-limit-mix(no-limit 101%, standard 1%)'].map(v => CSS.supports('dynamic-range-limit', v)).join()";
    assert_eq!(eval(&e, &mut page, js), "false,false,false,false");
}

#[test]
fn dynamic_range_limit_interpolates_as_a_mix() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const a = d.animate([{ dynamicRangeLimit: 'no-limit' }, { dynamicRangeLimit: 'standard' }], { duration: 1000, fill: 'both' }); a.pause(); a.currentTime = 250; getComputedStyle(d).dynamicRangeLimit";
    assert_eq!(eval(&e, &mut page, js), "dynamic-range-limit-mix(standard 25%, no-limit 75%)");
}

#[test]
fn animate_accepts_the_newer_discrete_properties() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    for (name, value) in [("interactivity", "inert"), ("printColorAdjust", "exact"), ("scrollTargetGroup", "auto")] {
        let js = format!("(() => {{ const a = d.animate([{{ {name}: '{value}' }}, {{ {name}: '{value}' }}], 1000); a.pause(); const v = getComputedStyle(d).{name}; a.cancel(); return v; }})()");
        assert_eq!(eval(&e, &mut page, &js), value, "{name}");
    }
}

#[test]
fn border_and_outline_widths_above_one_pixel_round_down() {
    let (e, mut page) = load("<!doctype html><div id=d style='border: solid 2.999px; outline: solid 2.999px'></div>");
    let js = "const c = getComputedStyle(d); c.borderTopWidth + ' ' + c.outlineWidth";
    assert_eq!(eval(&e, &mut page, js), "2px 2px");
}

#[test]
fn border_shape_interpolates_each_of_its_shapes() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let at = |from: &str, to: &str| format!("(() => {{ const a = d.animate([{{ borderShape: '{from}' }}, {{ borderShape: '{to}' }}], 1000); a.pause(); a.currentTime = 500; const v = getComputedStyle(d).borderShape; a.cancel(); return v; }})()");
    let one = "circle(10px at 10px 10px)";
    for (from, to, half) in [
        (one, "circle(30px at 30px 30px)", "circle(20px at 20px 20px)"),
        ("circle(20px at 10px 20px) circle(10px at 10px 20px)", "circle(40px at 30px 40px) circle(20px at 30px 40px)", "circle(30px at 20px 30px) circle(15px at 20px 30px)"),
        // Other shapes, or other boxes: at once, halfway.
        (one, "inset(4px)", "inset(4px)"),
        ("circle() border-box circle() content-box", "circle() content-box circle() border-box", "circle() content-box circle() border-box"),
        ("none", one, one),
    ] {
        assert_eq!(eval(&e, &mut page, &at(from, to)), half, "{from} to {to}");
    }
}

#[test]
fn text_values_compute_as_specified() {
    let (e, mut page) = load("<!doctype html><div id=d style='letter-spacing: 110%; line-break: normal; text-emphasis-color: rgb(2, 3, 4)'>text</div>");
    let js = "const c = getComputedStyle(d); [c.letterSpacing, c.lineBreak, c.textEmphasisColor].join('|')";
    assert_eq!(eval(&e, &mut page, js), "110%|normal|rgb(2, 3, 4)");
}

#[test]
fn computed_style_map_keeps_widths_numbers_and_times() {
    let (e, mut page) = load("<!doctype html><div id=d style='border-top-width: thick; line-height: 2; transition-delay: -3.14ms'></div>");
    let js = "const m = d.computedStyleMap(); [m.get('border-top-width'), m.get('line-height').unit, m.get('transition-delay'), getComputedStyle(d).borderTopWidth].join(' ')";
    assert_eq!(eval(&e, &mut page, js), "5px number -0.00314s 0px");
}

#[test]
fn typed_om_sets_initial_and_clamped_values() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const m = d.attributeStyleMap, c = d.computedStyleMap(); const out = []; for (const p of ['text-indent', 'word-spacing', 'outline-offset', 'scroll-margin-block-end']) { m.set(p, CSS.px(0)); out.push(String(m.get(p))); } for (const p of ['perspective', 'shape-margin', 'outline-width']) { m.set(p, CSS.em(-3)); out.push(String(m.get(p)), String(c.get(p))); } m.set('column-gap', CSS.percent(-3)); out.push(String(c.get('column-gap'))); out.join(' ')";
    assert_eq!(eval(&e, &mut page, js), "0px 0px 0px 0px calc(-3em) 0px calc(-3em) 0px calc(-3em) 0px 0%");
}

#[test]
fn typed_om_reifies_declared_and_computed_lists() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const m = d.attributeStyleMap, c = d.computedStyleMap(), kind = v => v.constructor.name; m.set('border-image-width', CSS.px(3)); m.set('background-size', CSS.px(4)); d.style.columnRuleStyle = 'dashed'; d.style.transitionProperty = 'width, height'; [kind(m.get('border-image-width')), kind(c.get('border-image-width')), kind(m.get('background-size')), kind(m.get('column-rule-style')), kind(c.get('column-rule-style')), m.get('transition-property')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "CSSUnitValue|CSSStyleValue|CSSUnitValue|CSSKeywordValue|CSSStyleValue|width, height");
}

#[test]
fn typed_om_serialization_and_transform_edges() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "let thrown = 'no'; try { CSSStyleValue.parse('--foo', ''); } catch (x) { thrown = x.name; } const p = new CSSPerspective(CSS.px(0)); p.length = 'none'; [String(new CSSUnparsedValue(['a', 'b'])), String(new CSSMathProduct(new CSSMathInvert(CSS.number(1)), 2)), String(new CSSPerspective(CSS.px(-1))), String(p), new CSSPerspective(CSS.px(0.5)).toMatrix().m34, thrown, 'attributeStyleMap' in HTMLElement.prototype, Object.hasOwn(Element.prototype, 'attributeStyleMap')].join('|')";
    assert_eq!(eval(&e, &mut page, js), "a/**/b|calc((1 / 1) * 2)|perspective(calc(-1px))|perspective(none)|-1|TypeError|true|false");
}

#[test]
fn registered_custom_properties_are_typed_only_when_computed() {
    let (e, mut page) = load("<!doctype html><style>@property --l { syntax: 'none | <length>+'; inherits: false; initial-value: 1px 2px; } @property --u { syntax: '<url>'; inherits: false; initial-value: url(a); }</style><div id=d></div>");
    let js = "const c = d.computedStyleMap(), kind = v => v.constructor.name; const out = [c.getAll('--l').map(String).join(), kind(c.get('--u'))]; d.style.setProperty('--l', 'none'); out.push(kind(c.get('--l')), kind(d.attributeStyleMap.get('--l'))); out.join('|')";
    assert_eq!(eval(&e, &mut page, js), "1px,2px|CSSStyleValue|CSSKeywordValue|CSSUnparsedValue");
}

#[test]
fn a_registered_data_type_name_takes_no_escapes() {
    let (e, mut page) = load("<!doctype html><div></div>");
    let js = r"let thrown = 'no'; try { CSS.registerProperty({name: '--e', syntax: '<\\6c ength>', inherits: false, initialValue: '10px'}); } catch (x) { thrown = x.name; } thrown";
    assert_eq!(eval(&e, &mut page, js), "SyntaxError");
}

#[test]
fn basic_shapes_serialize_canonically_as_specified() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); ['polygon(nonzero, 0px 0px, 10px 10px)', 'inset(10px round 0px)', 'path(nonzero, \"M 0 0 L 1 1\")', 'ellipse(5px)'].map(v => { t.style.clipPath = ''; t.style.clipPath = v; return t.style.clipPath; }).join('|')";
    assert_eq!(eval(&e, &mut page, js), "polygon(0px 0px, 10px 10px)|inset(10px)|path(\"M 0 0 L 1 1\")|");
}

#[test]
fn effect_properties_validate_and_canonicalize_what_is_specified() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); [['filter', 'grayscale(300%)'], ['filter', 'blur(0)'], ['filter', 'blur(-1px)'], ['backdrop-filter', 'drop-shadow(1px 2px red)'], ['mix-blend-mode', 'Multiply'], ['isolation', 'none'], ['object-fit', 'cover scale-down']].map(([p, v]) => { t.style[p] = ''; t.style.setProperty(p, v); return t.style.getPropertyValue(p); }).join('|')";
    assert_eq!(eval(&e, &mut page, js), "grayscale(100%)|blur(0px)||drop-shadow(red 1px 2px)|multiply||cover scale-down");
}

#[test]
fn the_mask_shorthand_expands_and_serializes() {
    let (e, mut page) = load("<!doctype html><div id=t></div><div id=c style='mask: url(a.png) 1px 2px / contain no-repeat fill-box view-box luminance'></div>");
    let js = "const t = document.getElementById('t'), s = t.style; s.mask = 'linear-gradient(red, blue) 10% no-clip'; const a = [s.mask, s.maskPosition, s.maskClip, s.maskOrigin, s.maskBorderSource].join('|'); s.mask = ''; a + '|' + s.length";
    assert_eq!(eval(&e, &mut page, js), "linear-gradient(red, blue) 10% center no-clip|10% center|no-clip|border-box|none|0");
    let js = "const c = getComputedStyle(document.getElementById('c')); [c.maskOrigin, c.maskClip, c.maskRepeat, c.maskMode].join('|')";
    assert_eq!(eval(&e, &mut page, js), "fill-box|view-box|no-repeat|luminance");
}

#[test]
fn image_rendering_computes_to_its_keyword_and_inherits() {
    let (e, mut page) = load("<!doctype html><div style='image-rendering: smooth'><div id=t></div></div><div id=u style='image-rendering: crisp-edges'></div>");
    let js = "['t', 'u'].map(i => getComputedStyle(document.getElementById(i)).imageRendering).join(' ')";
    assert_eq!(eval(&e, &mut page, js), "smooth crisp-edges");
}

#[test]
fn background_layers_blend_with_the_color_but_not_the_page() {
    let (e, page) = load("<!doctype html><style>body { margin: 0; background: lime } div { position: absolute; top: 0; width: 20px; height: 20px; background-image: linear-gradient(yellow, yellow) } #a { left: 0; background-color: blue; background-blend-mode: multiply } #b { left: 40px; background-blend-mode: difference }</style><div id=a></div><div id=b></div>");
    let mut canvas = rabbithole_gfx::Canvas::new(800, 600);
    e.render(&page, &mut canvas, 0.0, 0.0);
    let pixel = |x: usize| canvas.data[10 * 800 + x] & 0xffffff;
    // yellow x blue is black; with no color below it in its own group, a
    // blended layer is painted as is.
    assert_eq!(pixel(10), 0x000000);
    assert_eq!(pixel(50), 0xffff00);
}

#[test]
fn a_mixed_currentcolor_shadow_keeps_its_mix_in_the_computed_filter() {
    let (e, mut page) = load("<!doctype html><div style='color: red'><div id=t style='filter: drop-shadow(color-mix(in srgb, currentcolor, blue) 1px 1px)'></div></div><div style='color: red; filter: drop-shadow(1px 1px)'><div id=u style='color: lime; filter: inherit'></div></div>");
    let js = "['t', 'u'].map(i => getComputedStyle(document.getElementById(i)).filter).join('|')";
    let out = eval(&e, &mut page, js);
    let (mixed, followed) = out.split_once('|').unwrap();
    assert!(!mixed.contains("255, 0, 0"), "{mixed}");
    assert!(followed.contains("0, 255, 0"), "{followed}");
}

#[test]
fn lines_wrap_around_the_alpha_of_a_shape_image() {
    let float = |style: &str| format!("<div style='height:42px;clear:both'><div style='float:left;width:40px;height:40px;{style}'></div><span>x</span></div>");
    let half = "shape-outside:linear-gradient(to right, black 50%, transparent 50%)";
    let steps = "shape-outside:linear-gradient(to right, black 25%, rgb(0 0 0 / 40%) 25% 50%, transparent 50%)";
    let html = [float(half), float(steps), float(&format!("{steps};shape-image-threshold:0.5")), float(&format!("{half};shape-margin:5px")), float("shape-outside:linear-gradient(transparent, transparent)")].concat();
    let (e, mut page) = load(&format!("<!doctype html><style>body{{margin:0}}</style>{html}"));
    let js = "[...document.querySelectorAll('span')].map(s => Math.round(s.getBoundingClientRect().left - s.parentNode.getBoundingClientRect().left)).join()";
    assert_eq!(eval(&e, &mut page, js), "20,20,10,25,0");
    let js = "getComputedStyle(document.querySelector('div > div')).shapeOutside.startsWith('linear-gradient(')";
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn shapes_whose_commands_differ_as_written_animate_discretely() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let at = "var at = (from, to, time) => { const a = document.getElementById('t').animate([{ shapeOutside: from }, { shapeOutside: to }], { duration: 1000, fill: 'both' }); a.pause(); a.currentTime = time; const v = getComputedStyle(document.getElementById('t')).shapeOutside; a.cancel(); return v; };";
    let js = format!("{at} [at('shape(from 5px 5px, line to 10px 10px)', 'shape(from 5px 5px, line by 20px 20px)', 300), at('path(\"M 10 10 L 20 20\")', 'path(\"M 10 10 H 40\")', 300)].join('|')");
    assert_eq!(eval(&e, &mut page, &js), "shape(from 5px 5px, line to 10px 10px)|path(\"M 10 10 L 20 20\")");
    let js = format!("{at} at('path(\"M 5 5 q 0 80 10 10\")', 'shape(from 10% 10px, curve by 10% 10px with 10% 60px)', 0).includes('with 0% 80px')");
    assert_eq!(eval(&e, &mut page, &js), "true");
}

#[test]
fn the_computed_image_set_keeps_every_candidate() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); t.style.backgroundImage = \"image-set(url(http://a.test/1.png) 96dpi, linear-gradient(black, white) 2x type('image/x-none'))\"; getComputedStyle(t).backgroundImage";
    assert_eq!(eval(&e, &mut page, js), "image-set(url(\"http://a.test/1.png\") 1dppx, linear-gradient(rgb(0, 0, 0), rgb(255, 255, 255)) 2dppx type(\"image/x-none\"))");
    let js = "const u = document.getElementById('t'); u.style.backgroundImage = ''; u.style.backgroundImage = \"image-set(type('image/png') url(a.png) 1x)\"; u.style.cursor = 'image-set(linear-gradient(black, white) 1x)'; u.style.backgroundImage + u.style.cursor";
    assert_eq!(eval(&e, &mut page, js), "");
}

#[test]
fn a_shape_image_leaves_a_float_its_box_in_a_vertical_mode() {
    let (e, mut page) = load("<!doctype html><style>body { margin: 0 } .v { writing-mode: vertical-rl; width: 100px; height: 100px; font: 10px/10px monospace } .f { float: left; width: 40px; height: 40px }</style><div class=v><div class=f style='shape-outside: linear-gradient(transparent, transparent)'></div><span id=a>x</span></div><div class=v><div class=f></div><span id=b>x</span></div>");
    let js = "const r = id => { const e = document.getElementById(id), q = e.getBoundingClientRect(), p = e.parentNode.getBoundingClientRect(); return [q.x - p.x, q.y - p.y].join(); }; r('a') === r('b')";
    assert_eq!(eval(&e, &mut page, js), "true");
}

#[test]
fn image_colors_and_image_resolution_serialize_canonically() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); [['backgroundImage', 'image(rgb(0 128 255))'], ['backgroundImage', 'linear-gradient(hsl(240 100% 50%), red)'], ['image-resolution', 'snap 7.5dpi'], ['image-resolution', '3dpi snap from-image'], ['image-resolution', 'auto']].map(([p, v]) => { t.style[p] = ''; t.style[p] = v; return t.style[p]; }).join('|')";
    assert_eq!(eval(&e, &mut page, js), "image(rgb(0, 128, 255))|linear-gradient(rgb(0, 0, 255), red)|7.5dpi snap||");
    let js = "const u = document.getElementById('t'); u.style.backgroundImage = 'image(red)'; getComputedStyle(u).backgroundImage";
    assert_eq!(eval(&e, &mut page, js), "image(rgb(255, 0, 0))");
}

#[test]
fn a_computed_shape_path_keeps_horizontal_and_vertical_lines() {
    let (e, mut page) = load("<!doctype html><div id=t></div>");
    let js = "const t = document.getElementById('t'); t.style.clipPath = 'path(evenodd, \"M10,10h80v80z\")'; getComputedStyle(t).clipPath";
    assert_eq!(eval(&e, &mut page, js), "path(evenodd, \"M 10 10 H 90 V 90 Z\")");
}

#[test]
fn background_blend_mode_and_square_insets_animate() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let at = |name: &str, from: &str, to: &str, time: u32| format!("(() => {{ const a = d.animate([{{ {name}: '{from}' }}, {{ {name}: '{to}' }}], 1000); a.pause(); a.currentTime = {time}; const v = getComputedStyle(d).{name}; a.cancel(); return v; }})()");
    assert_eq!(eval(&e, &mut page, &at("backgroundBlendMode", "normal", "overlay", 300)), "normal");
    assert_eq!(eval(&e, &mut page, &at("backgroundBlendMode", "normal", "overlay", 600)), "overlay");
    assert_eq!(eval(&e, &mut page, &at("offsetPath", "inset(10px)", "inset(20px round 50%)", 0)), "inset(10px)");
    assert_eq!(eval(&e, &mut page, &at("offsetPath", "inset(10px)", "inset(20px round 50%)", 500)), "inset(15px round 25%)");
    let js = "['hue-rotate(calc(sign(50%) * 1deg))', 'hue-rotate(calc(2 * 45deg))'].map(v => CSS.supports('filter', v) + ':' + ((d.style.filter = '', d.style.filter = v), d.style.filter)).join('|')";
    assert!(eval(&e, &mut page, js).ends_with("|true:hue-rotate(calc(90deg))"), "{}", eval(&e, &mut page, js));
    assert_eq!(eval(&e, &mut page, "d.style.filter = ''; d.style.filter = 'hue-rotate(calc(sign(50%) * 1deg))'; d.style.filter"), "");
}

#[test]
fn a_hidden_input_stays_hidden_whatever_the_page_declares() {
    let (e, mut page) = load("<!doctype html><style>input { display: block; }</style><input type=hidden id=h><input type=HIDDEN id=i style='display: inline !important'><input id=t>");
    let js = "['h', 'i', 't'].map(id => getComputedStyle(document.getElementById(id)).display + document.getElementById(id).offsetHeight).join().replace(/[1-9]\\d*$/, '+')";
    assert_eq!(eval(&e, &mut page, js), "none0,none0,block+");
}

#[test]
fn computed_shorthands_of_pseudo_elements_combine_their_longhands() {
    let (e, mut page) = load(
        "<!doctype html><style>#t::before { content: 'x'; background: url(\"data:,\") no-repeat blue; margin: 4px; padding: 2px 3px; border-style: solid; }</style><div id=t>a</div>",
    );
    let js = "const t = document.getElementById('t'); const c = getComputedStyle(t, '::before'); [c.background, c.margin, c.padding, c.borderStyle, c.marginBlockStart, c.paddingInline, c.borderBlockWidth, c.fill].join('|')";
    assert_eq!(eval(&e, &mut page, js),
        "rgb(0, 0, 255) url(\"data:,\") no-repeat scroll 0% 0% / auto padding-box border-box|4px|2px 3px|solid|4px|3px|3px|rgb(0, 0, 0)");
    let js = "const d = document.getElementById('t'); [getComputedStyle(d).background, getComputedStyle(d, '::backdrop').background, getComputedStyle(d, '::backdrop').inset].join('|')";
    let empty = "rgba(0, 0, 0, 0) none repeat scroll 0% 0% / auto padding-box border-box";
    assert_eq!(eval(&e, &mut page, js), format!("{empty}|{empty}|0px"));
}

#[test]
fn disabled_and_alternate_style_sheet_links_do_not_apply() {
    let (e, mut page) = load(
        "<!doctype html><link id=a rel=stylesheet disabled href='data:text/css,%23t{color:red}'><link id=b rel='alternate stylesheet' href='data:text/css,%23t{background-color:red}'><div id=t>x</div>",
    );
    let read = "[getComputedStyle(t).color, getComputedStyle(t).backgroundColor, document.getElementById('a').sheet === null].join('|')";
    assert_eq!(eval(&e, &mut page, read), "rgb(0, 0, 0)|rgba(0, 0, 0, 0)|true");
    // Removing `disabled` enables the sheet, the alternate one too.
    let enable = "a.disabled = false; b.disabled = true; b.disabled = false; 1";
    eval(&e, &mut page, enable);
    assert_eq!(eval(&e, &mut page, read), "rgb(255, 0, 0)|rgb(255, 0, 0)|false");
}

#[test]
fn check_visibility_follows_boxes_and_the_flat_tree() {
    let (e, mut page) = load(
        "<!doctype html><div style='display:none'><p id=a></p></div><details><summary id=s>s</summary><p id=b></p></details><div id=h><p id=c></p></div><p id=d></p>",
    );
    let js = "h.attachShadow({mode:'open'}); [a, b, s, c, d].map(n => n.checkVisibility()).join()";
    assert_eq!(eval(&e, &mut page, js), "false,false,true,false,true");
}

#[test]
fn setting_a_style_property_to_its_value_records_no_mutation() {
    let (e, mut page) = load("<!doctype html><div id=t style='height:100px'></div>");
    let js = "const o = new MutationObserver(() => {}); o.observe(t, {attributes: true}); t.style.height = '100px'; t.style.setProperty('height', '100px'); const same = o.takeRecords().length; t.style.height = '101px'; [same, o.takeRecords().length].join()";
    assert_eq!(eval(&e, &mut page, js), "0,1");
}

#[test]
fn transition_all_allow_discrete_keeps_a_box_while_it_leaves() {
    // CSS Display 4: `display` to `none` flips at the end of the transition,
    // also when `all` names it.
    let (e, mut page) = load("<!doctype html><style>#t { transition: all 100s allow-discrete } #t.gone { display: none; opacity: 0 }</style><div id=t>x</div>");
    let js = "getComputedStyle(t).display; t.className = 'gone'; getComputedStyle(t).display";
    assert_eq!(eval(&e, &mut page, js), "block");
}

#[test]
fn target_is_an_element_of_the_document() {
    let (e, mut page) = load("<!doctype html><div id=box><p id=target><b>x</b></p></div><div id=host></div>");
    let js = "location.hash = 'target'; \
        const loose = document.createElement('div'); loose.innerHTML = box.innerHTML; \
        const part = document.createDocumentFragment(); part.append(box.firstChild.cloneNode(true)); \
        host.attachShadow({mode: 'open'}).innerHTML = box.innerHTML; \
        [loose, part, host.shadowRoot].map(r => { const p = r.querySelector('p'); \
            return [r.querySelector(':target'), r.querySelectorAll(':target').length, p.matches(':target'), p.firstChild.closest(':target')].map(v => v === null ? 0 : +v) }) + '|' + \
        [document.querySelector(':target') === target, box.querySelectorAll(':target').length, target.matches(':target'), target.firstChild.closest(':target') === target]";
    assert_eq!(eval(&e, &mut page, js), "0,0,0,0,0,0,0,0,0,0,0,0|true,1,true,true");
    // In the document from now on, and out of it again.
    let js = "const was = target; box.remove(); document.body.append(loose); const a = loose.firstChild.matches(':target'); loose.remove(); [a, loose.firstChild.matches(':target'), was.matches(':target')].join()";
    assert_eq!(eval(&e, &mut page, js), "true,false,false");
}

#[test]
fn select_focuses_a_field_without_scrolling_to_it() {
    let (e, mut page) = load("<!doctype html><div id=box style='height:100px;overflow:scroll'><input id=i value=text style='display:block;margin-top:120px'></div>\
        <textarea id=t style='display:block;margin-top:2000px'>text</textarea>");
    let js = "const seen = []; for (const f of [i, t]) { f.select(); seen.push(document.activeElement === f, f.selectionEnd, box.scrollTop, scrollY) } seen.join()";
    assert_eq!(eval(&e, &mut page, js), "true,4,0,0,true,4,0,0");
    assert_eq!(eval(&e, &mut page, "i.focus(); [box.scrollTop > 0, document.activeElement === i].join()"), "true,true");
}
