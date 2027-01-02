//! Changes that an incremental restyle or layout must notice: each flush is
//! compared with a computation from scratch (`RH_VERIFY_INCREMENTAL`), whose
//! mismatches reach the script as errors.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

/// Load `html`, run `script` (which logs) and return what it logged.
fn run(html: &str, script: &str) -> Vec<String> {
    std::env::set_var("RH_VERIFY_INCREMENTAL", "1");
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let url = Url::parse("https://example.test/").unwrap();
    let mut p = e.load_html(&format!("<!doctype html>{html}"), url, Viewport { width: 400.0, height: 300.0 });
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(50));
    p.take_console();
    e.eval_in_page(&mut p, &format!("const $ = (i) => document.getElementById(i), cs = (n, k) => getComputedStyle(typeof n === 'string' ? $(n) : n)[k];\n{script}; 0"));
    p.take_console().into_iter().map(|(_, m)| m).collect()
}

#[test]
fn every_inherited_property_reaches_the_children() {
    let out = run(
        "<div id=a><p id=b></p></div>",
        "const seen = [];
        for (const [k, v] of [['listStyleImage', 'url(\"data:,a\")'], ['textEmphasisPosition', 'over right'], ['textEmphasisPosition', 'under left'], ['interpolateSize', 'allow-keywords'], ['fontSizeAdjust', '0.7']]) {
            $('b').offsetTop; $('a').style[k] = v; $('b').offsetTop; seen.push(cs('b', k) === cs('a', k) && cs('b', k) !== '');
        }
        console.log(seen.join());",
    );
    assert_eq!(out, vec!["true,true,true,true,true"]);
}

#[test]
fn the_element_that_gives_the_focus_to_a_descendant_loses_its_style() {
    let out = run(
        "<style>:focus { color: rgb(1, 1, 1) } :focus-within { text-indent: 1px }</style><div id=a tabindex=0><p id=b tabindex=0></p></div>",
        "const all = () => ['a', 'b'].map((i) => { $(i).offsetTop; return cs(i, 'color'); }).join('/');
        for (const i of ['a', 'b', 'a']) { $(i).focus(); console.log(all()); }",
    );
    assert_eq!(out, vec!["rgb(1, 1, 1)/rgb(1, 1, 1)", "rgb(0, 0, 0)/rgb(1, 1, 1)", "rgb(1, 1, 1)/rgb(1, 1, 1)"]);
}

#[test]
fn text_changes_turn_the_direction_of_auto_elements() {
    let out = run(
        "<div id=a dir=auto><p id=b>a</p></div><bdi id=c>a</bdi>",
        "const all = () => { $('a').offsetTop; return ['a', 'b', 'c'].map((i) => cs(i, 'direction')).join(); };
        const out = [all()];
        $('b').firstChild.data = $('c').firstChild.data = '\\u05ea'; out.push(all());
        $('b').textContent = $('c').textContent = 'a'; out.push(all());
        $('a').prepend(Object.assign(document.createElement('p'), { dir: 'rtl', textContent: '\\u05ea' })); out.push(all());
        $('a').firstChild.dir = ''; out.push(all());
        $('a').firstChild.remove(); $('b').remove(); $('a').append('\\u05ea'); out.push([cs('a', 'direction')].join());
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["ltr,ltr,ltr rtl,rtl,rtl ltr,ltr,ltr ltr,ltr,ltr rtl,rtl,ltr rtl"]);
}

#[test]
fn slotted_elements_and_parts_follow_what_their_selectors_name() {
    let out = run(
        "<style>.on #h::part(p) { color: rgb(1, 1, 1) } #h.own::part(p) { color: rgb(2, 2, 2) }</style><div id=w><div id=h><b id=l></b></div></div>",
        "const root = $('h').attachShadow({ mode: 'open' });
        root.innerHTML = '<style>.o ::slotted(b) { color: rgb(3, 3, 3) } .i::slotted(b) { color: rgb(4, 4, 4) }</style><div><u part=p>x</u><slot></slot></div>';
        const u = root.querySelector('u'), box = root.querySelector('div'), slot = root.querySelector('slot');
        const all = () => { $('w').offsetTop; return cs(u, 'color') + cs('l', 'color'); };
        const out = [all()];
        for (const [n, c] of [[$('w'), 'on'], [$('h'), 'own'], [$('h'), ''], [$('w'), ''], [box, 'o'], [slot, 'i'], [slot, ''], [box, '']]) { n.className = c; out.push(all()); }
        console.log(out.join(' ').replaceAll('rgb', '').replaceAll(', ', ''));",
    );
    assert_eq!(out, vec!["(000)(000) (111)(000) (222)(000) (111)(000) (000)(000) (000)(333) (000)(444) (000)(333) (000)(000)"]);
}

#[test]
fn a_host_that_has_something_follows_the_children_of_its_shadow_root() {
    let out = run(
        "<div id=h></div>",
        "const root = $('h').attachShadow({ mode: 'open' });
        root.innerHTML = '<style>:host:has(.x) { color: rgb(1, 1, 1) }</style><i></i>';
        const all = () => { $('h').offsetTop; return cs('h', 'color'); };
        const out = [all()], n = document.createElement('b'); n.className = 'x';
        for (const step of [() => root.prepend(n), () => n.remove(), () => root.append(n), () => n.remove()]) { step(); out.push(all()); }
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["rgb(0, 0, 0) rgb(1, 1, 1) rgb(0, 0, 0) rgb(1, 1, 1) rgb(0, 0, 0)"]);
}

#[test]
fn style_queries_follow_the_line_height_they_compare() {
    let out = run(
        "<style>@container style(1rlh > 28px) { #r { color: rgb(1, 1, 1) } } @container style(1lh > 40px) { #l { color: rgb(1, 1, 1) } }</style>
        <div id=c><p style='font-size: 10px; line-height: 12px'><b id=r></b></p></div><p id=q><b id=l></b></p>",
        "const all = () => { $('c').offsetTop; return cs('r', 'color') + cs('l', 'color'); };
        const out = [all()];
        document.documentElement.style.lineHeight = '30px'; out.push(all());
        $('q').style.lineHeight = '50px'; out.push(all());
        document.documentElement.style.lineHeight = ''; $('q').style.lineHeight = ''; out.push(all());
        console.log(out.join(' ').replaceAll('rgb', '').replaceAll(', ', ''));",
    );
    assert_eq!(out, vec!["(000)(000) (111)(000) (111)(111) (000)(000)"]);
}

#[test]
fn a_box_at_its_fallback_position_stays_there_when_another_box_comes() {
    let out = run(
        "<style>body { margin: 0 } .cb { position: relative; width: 100px; height: 50px } .abs { position: absolute; left: 0; width: 150px; height: 5px; position-try-fallbacks: --f }
        .hide { position-visibility: no-overflow; left: 1px; position-try-fallbacks: none } @position-try --f { width: 50px; left: 50px }</style>",
        "const boxes = [], all = () => boxes.map((b) => b.offsetLeft + ':' + b.offsetWidth).join(), out = [];
        // (All within one task: no frame has recorded the chosen options yet.)
        for (const c of ['abs', 'abs', 'abs hide', 'abs']) {
            const cb = document.createElement('div'); cb.className = 'cb'; cb.innerHTML = `<div class='${c}'></div>`;
            document.body.append(cb); boxes.push(cb.firstChild); out.push(all());
        }
        boxes[0].style.height = '6px'; out.push(all());
        boxes[2].style.width = '10px'; out.push(all());
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["50:50 50:50,50:50 50:50,50:50,1:150 50:50,50:50,1:150,50:50 50:50,50:50,1:150,50:50 50:50,50:50,1:10,50:50"]);
}

#[test]
fn a_page_whose_root_is_replaced_keeps_no_old_styles() {
    let out = run(
        "<div id=a>text</div>",
        "const a = $('a'); document.body.offsetTop; document.replaceChild(a, document.documentElement); a.offsetTop; console.log(document.documentElement === a);",
    );
    assert_eq!(out, vec!["true"]);
}

#[test]
fn sibling_counts_follow_the_siblings_that_come_and_go() {
    let out = run(
        "<style>@property --n { syntax: '<integer>'; inherits: true; initial-value: 0 }
        @property --len { syntax: '<length>'; inherits: true; initial-value: 0px }
        #t { z-index: sibling-index(); --n: sibling-count() } #u { order: var(--n) }
        .box { container-type: inline-size; width: 100px } #q { --m: no }
        @container (width = calc(100px * sibling-index())) { #q { color: rgb(1, 1, 1) } }
        @container style(--len: calc(100px * sibling-index())) { #q { --m: yes } }</style>
        <div><i id=a></i><b id=t><u id=u></u></b><i style='order: sibling-index()' id=s></i></div>
        <div id=w><i id=r></i><div class=box style='--len: 100px'><b id=q></b></div></div>",
        "const all = () => [cs('t', 'zIndex'), cs('u', 'order'), cs('s', 'order'), cs('q', 'color'), getComputedStyle($('q')).getPropertyValue('--m')].join(' ');
        const out = [all()];
        $('a').remove(); $('r').remove(); out.push(all());
        $('w').prepend(document.createElement('i')); out.push(all());
        console.log(out.join(' | '));",
    );
    assert_eq!(out, vec!["2 3 3 rgb(0, 0, 0) no | 1 2 2 rgb(1, 1, 1) yes | 1 2 2 rgb(0, 0, 0) no"]);
}

#[test]
fn keyframes_follow_the_siblings_and_units_they_compute_with() {
    let out = run(
        "<style>@keyframes a { from { z-index: sibling-index(); margin-left: 2em } to { z-index: 1; margin-left: 0px } }
        #t { animation: a 1000s step-end; position: relative; font-size: 10px }</style><div><i id=r></i><b id=t></b></div>",
        "const all = () => cs('t', 'zIndex') + ' ' + cs('t', 'marginLeft');
        const out = [all()];
        $('r').remove(); out.push(all());
        $('t').style.fontSize = '20px'; out.push(all());
        console.log(out.join(', '));",
    );
    assert_eq!(out, vec!["2 20px, 1 20px, 1 40px"]);
}

#[test]
fn root_font_units_follow_the_root() {
    let out = run(
        "<style>html { font-size: 10px; line-height: 2 } body { line-height: 3 } #a { width: 10rlh } #b { width: 10rcap; font-size: 30px } #c { width: 10cap }</style>
        <div id=a></div><div id=b></div><div id=c></div>",
        "const all = () => [cs('a', 'width'), cs('b', 'width') !== '0px', cs('c', 'width') !== '0px', CSS.supports('width', '1rex') && CSS.supports('width', '1ric') && CSS.supports('width', '1rch')].join(',');
        const out = [all()];
        document.documentElement.style.lineHeight = '4'; out.push(all());
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["200px,true,true,true 400px,true,true,true"]);
}

#[test]
fn style_queries_read_the_attributes_of_their_container() {
    let out = run(
        "<style>#c { --v: 'a b' } @container style(--v: attr(data-v)) { #t { color: rgb(1, 1, 1) } }</style><div id=c data-v=''><b id=t></b></div>",
        "const all = () => { $('c').offsetTop; return cs('t', 'color'); };
        const out = [all()];
        $('c').setAttribute('data-v', 'a b'); out.push(all());
        $('c').removeAttribute('data-v'); out.push(all());
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["rgb(0, 0, 0) rgb(1, 1, 1) rgb(0, 0, 0)"]);
}

#[test]
fn style_queries_read_svg_attributes_by_their_written_names() {
    let out = run(
        "<style>#c { --v: '1 1' } #t { color: rgb(1, 1, 1) } @container style(--v: attr(viewBox)) { #t { color: rgb(2, 2, 2) } }</style><svg id=c viewBox=''><foreignObject id=t>x</foreignObject></svg>",
        "const out = [cs('t', 'color')];
        $('c').setAttribute('viewBox', '1 1'); out.push(cs('t', 'color'));
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["rgb(1, 1, 1) rgb(2, 2, 2)"]);
}

#[test]
fn registered_lengths_that_feed_a_font_property_measure_the_parent() {
    let out = run(
        "<style>@property --w { syntax: '<number>'; inherits: false; initial-value: 0 }
        @property --p { syntax: '<percentage>'; inherits: false; initial-value: 0% }
        #c { font-size: 30px } #t { font-size: 10px; --w: calc(1 * tan(atan2(1em, 1px))) }</style><div id=c><div id=t></div></div>",
        "const t = $('t'), get = (n) => getComputedStyle(t).getPropertyValue(n);
        const out = [get('--w')];
        t.style.fontWeight = 'var(--w)'; out.push(get('--w'), cs('t', 'fontWeight'));
        t.style.setProperty('--p', 'calc(1% * tan(atan2(1em, 1px)))'); out.push(get('--p'));
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["10 30 30 10%"]);
}

#[test]
fn forwarded_parts_follow_the_attributes_that_forward_them() {
    let out = run(
        "<style>#h::part(out) { color: rgb(1, 1, 1) } #h::part(out):disabled { color: rgb(2, 2, 2) } #h::part(out)::selection { color: rgb(3, 3, 3) }
        #h::part(in) { text-indent: 5px }</style><div id=h></div>",
        "const a = $('h').attachShadow({ mode: 'open' });
        a.innerHTML = '<div exportparts=\"in: out\"></div>';
        const mid = a.firstChild, b = mid.attachShadow({ mode: 'open' });
        b.innerHTML = '<style>input { color: rgb(9, 9, 9) }</style><input part=in>';
        const i = b.querySelector('input');
        const all = () => { $('h').offsetTop; return cs(i, 'color') + cs(i, 'textIndent') + getComputedStyle(i, '::selection').color; };
        const out = [all()];
        i.disabled = true; out.push(all());
        mid.setAttribute('exportparts', 'none'); out.push(all());
        mid.setAttribute('exportparts', 'x, in : out'); i.disabled = false; out.push(all());
        i.setAttribute('part', 'other'); out.push(all());
        console.log(out.join(' ').replaceAll('rgb', '').replaceAll(', ', ''));",
    );
    assert_eq!(out, vec!["(111)0px(333) (222)0px(333) (999)0px(999) (111)0px(333) (999)0px(999)"]);
}

#[test]
fn elements_transition_from_their_starting_style() {
    let out = run(
        "<style>b { transition: color 100s steps(2, start); color: rgb(0, 128, 0) }
        @starting-style { b { color: rgb(0, 0, 0) } }
        .shown::before { content: 'x' }</style><b id=t></b><b id=u style='display:none'></b><div id=c></div>",
        "const out = [cs('t', 'color'), cs('u', 'color')];
        $('u').style.display = ''; out.push(cs('u', 'color'));
        const made = document.createElement('b'); $('c').append(made); out.push(getComputedStyle(made).color);
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["rgb(0, 64, 0) rgb(0, 128, 0) rgb(0, 64, 0) rgb(0, 64, 0)"]);
}

#[test]
fn target_follows_fragment_navigations() {
    let out = run(
        "<style>:target { color: rgb(0, 128, 0) } div:has(:target) { text-indent: 3px }</style><div id=c><b id=t></b></div>",
        "const all = () => cs('t', 'color') + ' ' + cs('c', 'textIndent') + ' ' + $('t').matches(':target');
        const out = [all()];
        location.hash = 't'; out.push(all());
        location.hash = ''; out.push(all());
        console.log(out.join('; '));",
    );
    assert_eq!(out, vec!["rgb(0, 0, 0) 0px false; rgb(0, 128, 0) 3px true; rgb(0, 0, 0) 0px false"]);
}

#[test]
fn media_query_lists_report_after_resize_in_the_order_they_were_made() {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    let url = Url::parse("https://example.test/").unwrap();
    let mut p = e.load_html("<!doctype html><iframe id=f width=200 height=100 style='border: 0'></iframe>", url, Viewport { width: 400.0, height: 300.0 });
    let settle = |e: &mut Engine, p: &mut _| e.settle_for_snapshot(p, std::time::Duration::from_millis(100));
    settle(&mut e, &mut p);
    p.take_console();
    e.eval_in_page(&mut p, "window.log = []; const f = document.getElementById('f'), w = f.contentWindow;
        w.matchMedia('(min-width: 150px)').addEventListener('change', () => log.push('first'));
        w.matchMedia('(max-height: 50px)').addEventListener('change', () => log.push('second'));
        w.addEventListener('resize', () => log.push('resize'));
        requestAnimationFrame(() => requestAnimationFrame(() => { f.width = '100'; f.height = '50'; })); 0");
    // On a busy machine one round may end before the second frame has run.
    let start = std::time::Instant::now();
    while e.eval_in_page(&mut p, "log.length > 0") != "true" && start.elapsed() < std::time::Duration::from_secs(10) {
        settle(&mut e, &mut p);
    }
    settle(&mut e, &mut p);
    e.eval_in_page(&mut p, "console.log(log.join(' ')); 0");
    let out: Vec<String> = p.take_console().into_iter().map(|(_, m)| m).collect();
    assert_eq!(out, vec!["resize first second"]);
}

#[test]
fn a_root_that_starts_to_snap_is_snapped_without_a_new_layout() {
    let out = run(
        "<style>body { margin: 0 } #tall { height: 4000px } #t { position: absolute; top: 100px; height: 10px; width: 10px; scroll-snap-align: start }</style><div id=tall></div><div id=t></div>",
        "const root = document.documentElement, out = [root.scrollTop];
        root.style.scrollSnapType = 'y mandatory'; out.push(root.scrollTop);
        console.log(out.join(' '));",
    );
    assert_eq!(out, vec!["0 100"]);
}

#[test]
fn file_selector_buttons_in_shadow_trees_answer_computed_style() {
    let out = run(
        "<style>input::file-selector-button { border-top-width: 1px; border-top-style: solid } #h::part(p)::file-selector-button { border-top-width: 7px }</style><div id=h></div><input type=file id=f>",
        "const r = $('h').attachShadow({ mode: 'open' });
        r.innerHTML = '<style>::file-selector-button { border: 3px double black }</style><input type=file part=p>';
        const of = (e) => { const s = getComputedStyle(e, '::file-selector-button'); return s.borderTopWidth + ' ' + s.borderTopStyle; };
        console.log(of($('f')) + ', ' + of(r.querySelector('input')));",
    );
    assert_eq!(out, vec!["1px solid, 7px double"]);
}

#[test]
fn only_the_legend_of_a_fieldset_is_laid_out_as_a_block() {
    let out = run(
        "<fieldset><legend id=a style='display: inline'>a</legend></fieldset><p>x <legend id=b style='display: inline'>b</legend></p><legend id=c style='display: none'>c</legend>
        <fieldset><legend id=d style='display: inline-flex; width: 90px'><i style='width: 9px; height: 20px'></i><i style='width: 9px; height: 20px'></i></legend></fieldset>
        <legend style='display: table'><legend style='display: table-row'><legend id=e style='display: table-cell'>e</legend><legend id=f style='display: table-cell'>f</legend></legend></legend>
        <fieldset><legend id=g style='display: inline; float: left'>g</legend></fieldset>",
        "const box = (id) => document.getElementById(id).getBoundingClientRect();
        console.log(['a', 'b', 'c', 'd', 'e', 'g'].map((id) => cs(id, 'display')).join());
        console.log(box('a').width > 0, box('b').left > 10, box('d').height, box('d').width, box('e').top === box('f').top);",
    );
    assert_eq!(out, vec!["inline,inline,none,inline-flex,table-cell,block", "true true 20 94 true"]);
}

#[test]
fn a_rule_for_what_is_in_a_foreign_object_applies_hidden_or_not() {
    // (Selectors match the names of SVG elements without looking at the case of their letters.)
    for svg in ["", "display:none"] {
        let out = run(
            &format!("<style>foreignObject > .t, FOREIGNOBJECT .u {{ color: rgb(0, 128, 0) }}</style><svg style='{svg}'><foreignObject width=50 height=50><div class=t id=t>x</div><p><b class=u id=u>y</b></p></foreignObject></svg>"),
            "console.log(cs('t', 'color'), cs('u', 'color'))",
        );
        assert_eq!(out, vec!["rgb(0, 128, 0) rgb(0, 128, 0)"], "{svg}");
    }
}
