//! CSS Fonts and CSS Font Loading: declaration grammar, `@font-face`,
//! `@font-feature-values` and `@font-palette-values` rules, and the
//! `FontFace` / `FontFaceSet` interfaces.
use crate::tests::{run, setup};

fn logs(script: &str) -> Vec<String> {
    let (mut env, mut host) = setup("<!doctype html><html><body><div id=t></div></body></html>");
    run(&mut env, &mut host, script)
}

#[test]
fn font_longhand_values_are_validated_and_canonical() {
    let out = logs(
        r#"
        const e = document.getElementById('t');
        const set = (p, v) => { e.style[p] = ''; e.style[p] = v; return e.style[p]; };
        console.log(JSON.stringify([
          set('fontVariant', 'normal none'), set('fontVariant', 'small-caps normal'),
          set('fontVariant', 'sub tabular-nums common-ligatures'),
          set('fontSynthesis', 'small-caps style weight'), set('fontSynthesis', 'none weight'),
          set('fontSizeAdjust', 'ex-height 0.5'), set('fontSizeAdjust', 'cap-height 0.8'), set('fontSizeAdjust', '-10'),
          set('fontVariationSettings', "'wght' 1e3"), set('fontVariationSettings', '"wgt" 700'),
          set('fontFeatureSettings', '"liga" off'), set('fontFeatureSettings', 'dlig'),
          set('fontLanguageOverride', '"ENG "'), set('fontLanguageOverride', '"turkish"'),
          set('fontVariantAlternates', 'swash(a, b)'), set('fontVariantAlternates', 'swash(a) stylistic(b)'),
          set('fontSize', '-10px'), set('fontStretch', 'condensed expanded'),
        ]));
        "#,
    );
    assert_eq!(
        out[0],
        r#"["","","common-ligatures tabular-nums sub","weight style small-caps","","0.5","cap-height 0.8","","\"wght\" 1000","","\"liga\" 0","","\"ENG\"","","","stylistic(b) swash(a)","",""]"#
    );
}

#[test]
fn font_shorthand_and_family_reject_bad_families_in_rules() {
    let out = logs(
        r#"
        const sheet = new CSSStyleSheet();
        const text = (decl) => { while (sheet.cssRules.length) sheet.deleteRule(0); sheet.insertRule(`.a { ${decl} }`, 0); return sheet.cssRules[0].style.cssText; };
        console.log(JSON.stringify([
          text('font-family: 0simple'), text('font: 16px 0simple'), text('font-family: unset, simple'),
          text("font-family: arial, 'times' new roman"), text('font-family: a b, c'),
        ]));
        "#,
    );
    assert_eq!(out[0], r#"["","","","","font-family: a b, c;"]"#);
}

#[test]
fn font_face_descriptors_are_parsed() {
    let out = logs(
        r#"
        const sheet = new CSSStyleSheet();
        const read = (decl, prop) => { while (sheet.cssRules.length) sheet.deleteRule(0); sheet.insertRule(`@font-face { ${decl} }`, 0); return sheet.cssRules[0].style.getPropertyValue(prop); };
        console.log(JSON.stringify([
          read('font-weight: lighter', 'font-weight'), read('font-weight: 500 500', 'font-weight'),
          read('font-weight: calc(100.5*3 + 50.5)', 'font-weight'), read('font-stretch: 100', 'font-stretch'),
          read('font-style: oblique 0deg', 'font-style'), read('font-style: oblique 20deg 10deg', 'font-style'),
          read('src: url(foo.ttf) format(xyzzy)', 'src'), read('src: url(foo.ttf) format(woff) tech(color-COLRv0)', 'src'),
          read('src: local(A  B), url(x.ttf) format(bad)', 'src'), read('size-adjust: -5%', 'size-adjust'),
          read('unicode-range: U+0020-007F, u+4??', 'unicode-range'), read('font-display: swap', 'font-display'),
          sheet.cssRules[0].style.constructor.name,
        ]));
        "#,
    );
    assert_eq!(
        out[0],
        r#"["","500","calc(352)","","normal","oblique 20deg 10deg","","url(\"foo.ttf\") format(woff) tech(color-colrv0)","local(A B)","","U+20-7F, U+400-4FF","swap","CSSFontFaceDescriptors"]"#
    );
}

#[test]
fn font_feature_values_rule_serializes_in_a_fixed_order() {
    let out = logs(
        r#"
        const sheet = new CSSStyleSheet();
        sheet.insertRule('@font-feature-values Example { @styleset { z: 1; a: 2; z: 4 } @swash { pretty: 1 } @annotation { x: 1 2 } @character-variant { cv: 1 2 } }');
        const rule = sheet.cssRules[0];
        console.log(rule.cssText);
        console.log([...rule.styleset.keys()].join(','), rule.styleset.get('z').join(' '));
        rule.styleset.set('q', [5, 6]);
        console.log(rule.cssText.includes('q: 5 6;'), rule.fontFamily, rule instanceof CSSFontFeatureValuesRule);
        let bad = 'none';
        try { sheet.insertRule('@font-feature-values a, sans-serif { }'); } catch (e) { bad = e.name; }
        console.log(bad);
        "#,
    );
    assert_eq!(out[0], "@font-feature-values Example { @swash { pretty: 1; } @character-variant { cv: 1 2; } @styleset { z: 4; a: 2; } }");
    assert_eq!(out[1], "z,a 4");
    assert_eq!(out[2], "true Example true");
    assert_eq!(out[3], "SyntaxError");
}

#[test]
fn font_palette_values_rule_keeps_the_last_valid_descriptors() {
    let out = logs(
        r#"
        const sheet = new CSSStyleSheet();
        sheet.insertRule('@font-palette-values --A { font-family: foo; font-family: bar, baz; base-palette: 1; base-palette: dark; override-colors: 0 #123, 1 green; }');
        sheet.insertRule('@font-palette-values --B { font-family: a, serif; override-colors: 0 currentcolor; base-palette: -1; }');
        const [b, a] = sheet.cssRules;
        console.log(a.name, '|', a.fontFamily, '|', a.basePalette, '|', a.overrideColors);
        console.log(b.constructor.name, '|', b.fontFamily, '|', b.overrideColors, '|', b.cssText);
        "#,
    );
    assert_eq!(out[0], "--A | bar, baz | dark | 0 rgb(17, 34, 51), 1 green");
    assert!(out[1].starts_with("CSSFontPaletteValuesRule |  |  | @font-palette-values --B { }"), "{out:?}");
}

#[test]
fn font_face_api_validates_descriptors_and_sources() {
    let out = logs(
        r#"
        const err = (f) => { try { f(); return 'none'; } catch (e) { return e.constructor.name + ':' + e.name; } };
        const face = new FontFace('Test', 'url(/f.woff2)', { weight: '700', width: 'expanded' });
        const bad = new FontFace('Bad', 'url(/f.woff2)', { ascentOverride: '-50%' });
        const quoted = new FontFace('a  b', 'url(/f.woff2)');
        console.log(face.weight, face.width, face.stretch, face.status, bad.status, quoted.family);
        face.stretch = '125%';
        console.log(face.width, err(() => { face.ascentOverride = '10px'; }), err(() => { face.width = 'invalid'; }), face.width);
        const loads = [];
        bad.loaded.catch((e) => loads.push('bad ' + e.constructor.name + ':' + e.name));
        const local = new FontFace('L', 'local(nonexistent-font-name)');
        document.fonts.add(local);
        local.load().catch((e) => loads.push('local ' + e.name));
        document.fonts.load('initial').catch((e) => loads.push('wide ' + (e instanceof DOMException) + ':' + e.name));
        document.fonts.load('var(--x) serif').catch((e) => loads.push('var ' + e.name));
        Promise.resolve().then(() => Promise.resolve()).then(() => Promise.resolve()).then(() => console.log(loads.sort().join('|')));
        console.log(err(() => new FontFaceSet([])), err(() => document.fonts.check()), document.fonts.check('12px Nothing'));
        console.log(FontFace.prototype.hasOwnProperty('width'), Object.getOwnPropertyDescriptor(FontFace.prototype, 'weight').get.name);
        "#,
    );
    assert_eq!(out[0], "700 expanded expanded unloaded error \"a  b\"");
    assert_eq!(out[1], "125% DOMException:SyntaxError DOMException:SyntaxError 125%");
    assert_eq!(out[2], "TypeError:TypeError TypeError:TypeError true");
    assert_eq!(out[3], "true get weight");
    assert_eq!(out[4], "bad DOMException:SyntaxError|local NetworkError|var SyntaxError|wide true:SyntaxError");
}

#[test]
fn generic_family_oblique_angle_and_large_percentages_round_trip() {
    let out = logs(
        r#"
        const e = document.getElementById('t');
        const sheet = new CSSStyleSheet();
        sheet.insertRule('@font-face { font-family: a; src: local(x); ascent-override: 100000000000% }');
        e.style.fontStyle = 'oblique 14deg';
        console.log(e.style.fontStyle, sheet.cssRules[0].style.getPropertyValue('ascent-override'), CSSRule.FONT_PALETTE_VALUES_RULE);
        let err = '';
        document.fonts.load('25px generic(kai)').catch((x) => { err = x.name; });
        Promise.resolve().then(() => Promise.resolve()).then(() => console.log('generic:' + err));
        "#,
    );
    assert_eq!(out[0], "oblique 14deg 100000000000% undefined");
    assert_eq!(out[1], "generic:");
}

#[test]
fn text_and_writing_mode_values_are_validated_and_computed() {
    let out = logs(
        r#"
        const e = document.getElementById('t');
        const set = (p, v) => { e.style[p] = ''; e.style[p] = v; return e.style[p]; };
        const computed = (p, v) => { set(p, v); return getComputedStyle(e)[p]; };
        console.log(JSON.stringify([
          set('direction', 'auto'), set('writingMode', 'horizontal-tb vertical-rl'), set('writingMode', 'tb-rl') !== '',
          set('textOrientation', 'mixed upright'), set('tabSize', 'calc(40% + 50px)'), set('fontStyle', 'oblique 0deg'),
          computed('letterSpacing', '110%'), computed('lineBreak', 'normal'), computed('textEmphasisColor', 'rgb(2, 3, 4)'),
        ]));
        "#,
    );
    assert_eq!(out[0], r#"["","",true,"","","normal","110%","normal","rgb(2, 3, 4)"]"#);
}
