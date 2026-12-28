//! CSS Animations / Transitions correctness: discrete `display`,
//! `vertical-align` from `baseline`, event constructors, inherited and
//! `currentcolor` values that must not start transitions of their own.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn engine() -> Engine {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e
}

fn load(engine: &mut Engine, html: &str) -> Page {
    let url = Url::parse("https://example.test/").unwrap();
    let mut page = engine.load_html(html, url, Viewport { width: 400.0, height: 300.0 });
    engine.settle_for_snapshot(&mut page, std::time::Duration::from_millis(50));
    page
}

fn logs(page: &mut Page) -> Vec<String> {
    page.take_console().into_iter().map(|(_, m)| m).collect()
}

#[test]
fn display_animates_discretely_and_none_flips_inside_the_range() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><div id=t style='display: block'></div><script>
        const t = document.getElementById('t');
        const out = [];
        const sample = (from, to) => {
            const a = t.animate([{ display: from }, { display: to }], { duration: 1000, fill: 'both' });
            a.pause();
            const row = [0, 0.1, 0.9, 1].map((p) => { a.currentTime = p * 1000; return getComputedStyle(t).display; });
            a.cancel();
            return row.join(',');
        };
        console.log(sample('block', 'none'));
        console.log(sample('none', 'block'));
        console.log(sample('inline', 'block'));
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["block,block,block,none", "none,block,block,block", "inline,inline,block,block"]);
}

#[test]
fn vertical_align_baseline_interpolates_as_zero() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><span id=t>x</span><script>
        const t = document.getElementById('t');
        const a = t.animate([{ verticalAlign: 'baseline' }, { verticalAlign: '100px' }], { duration: 1000, fill: 'both' });
        a.pause();
        a.currentTime = 300;
        console.log(getComputedStyle(t).verticalAlign);
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["30px"]);
}

fn pending_css_pair(listeners: &str) -> (Engine, Page) {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
         @keyframes slide { from { left: 0 } to { left: 10px } }
         #t { position: relative; opacity: 1; transition: opacity 60s }
         #t.go { animation: slide 60s; opacity: 0 }
         </style><div id=t></div>",
    );
    let js = format!("const t = document.getElementById('t');
        {listeners}
        getComputedStyle(t).opacity;
        t.classList.add('go');
        const pending = t.getAnimations();
        pending.length");
    assert_eq!(e.eval_in_page(&mut p, &js), "2");
    (e, p)
}

#[test]
fn css_start_events_see_the_timeline_that_sampled_them() {
    let (e, mut p) = pending_css_pair(
        "function sample(e) {
            const a = t.getAnimations().find(x => e.type === 'animationstart'
                ? x instanceof CSSAnimation : x instanceof CSSTransition);
            console.log(e.type, a.currentTime, document.timeline.currentTime - a.startTime);
        }
        t.addEventListener('animationstart', sample);
        t.addEventListener('transitionstart', sample);",
    );
    // Simulate a busy task between requesting the animations and sampling
    // them. The elapsed time must still be zero on that first frame.
    std::thread::sleep(std::time::Duration::from_millis(32));
    let _ = e.tick(&mut p);
    let mut out = logs(&mut p);
    out.sort();
    assert_eq!(out, ["animationstart 0 0", "transitionstart 0 0"]);
    // Explicitly seeking a paused animation to a negative time remains valid.
    let seek = "const a = t.getAnimations()[0]; a.pause(); a.currentTime = -25; a.currentTime";
    assert_eq!(e.eval_in_page(&mut p, seek), "-25");
}

#[test]
fn css_cancel_events_use_the_timeline_of_the_synchronous_seek() {
    let (e, mut p) = pending_css_pair(
        "t.style.transitionDelay = '1s';
        function canceled(e) { console.log(e.type, Math.round(e.elapsedTime * 1e6)); }
        t.addEventListener('animationcancel', canceled);
        t.addEventListener('transitioncancel', canceled);",
    );
    let _ = e.tick(&mut p);
    // The wall clock moves between animation frames. A synchronous seek
    // and cancellation still share the same document timeline sample.
    std::thread::sleep(std::time::Duration::from_millis(32));
    let js = "for (const a of t.getAnimations()) {
        a.currentTime = a instanceof CSSAnimation ? 250 : 1000;
        a.timeline = null;
    }";
    e.eval_in_page(&mut p, js);
    let _ = e.tick(&mut p);
    let mut out = logs(&mut p);
    out.sort();
    // Compare in microseconds, ignoring only rounding in the timeline subtraction.
    assert_eq!(out, ["animationcancel 250000", "transitioncancel 0"]);
}

#[test]
fn animation_and_transition_events_follow_their_init_dictionaries() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><script>
        const bad = (f) => { try { f(); return 'no throw'; } catch (e) { return e.constructor.name; } };
        console.log(bad(() => new AnimationEvent()), bad(() => new TransitionEvent()));
        const a = new AnimationEvent('x', { animationName: 5, elapsedTime: '2.5', pseudoElement: null });
        console.log(typeof a.animationName, a.animationName, a.elapsedTime, a.pseudoElement);
        console.log(bad(() => new AnimationEvent('x', { elapsedTime: NaN })), bad(() => new TransitionEvent('x', { elapsedTime: 'sample' })));
        console.log(AnimationEvent.length, TransitionEvent.length, new TransitionEvent('x').propertyName === '');
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["TypeError TypeError", "string 5 2.5 null", "TypeError TypeError", "1 1 true"]);
}

#[test]
fn keyframes_rules_with_invalid_names_are_dropped() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
        @keyframes none { } @keyframes 12 { } @keyframes one two { } @keyframes \"\" { } @keyframes ok { } @keyframes \"quoted\" { }
        </style><script>
        console.log(document.styleSheets[0].cssRules.length, Array.from(document.styleSheets[0].cssRules).map((r) => r.name).join());
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["2 ok,quoted"]);
}

#[test]
fn inherited_values_and_currentcolor_start_no_transition_of_their_own() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
        #p { color: red; border: 4px solid; padding-left: 0; transition: color 100s, padding-left 100s }
        #c { padding-left: inherit; transition: padding-left 100s }
        </style><div id=p><div id=c>x</div></div><script>
        const p = document.getElementById('p'), c = document.getElementById('c');
        const seen = [];
        for (const el of [p, c]) for (const ty of ['transitionrun']) el.addEventListener(ty, (e) => seen.push(el.id + ':' + e.propertyName));
        getComputedStyle(p).color; getComputedStyle(c).paddingLeft;
        p.style.color = 'blue';
        p.style.paddingLeft = '20px';
        getComputedStyle(p).color; getComputedStyle(c).paddingLeft;
        requestAnimationFrame(() => requestAnimationFrame(() => console.log(seen.sort().join())));
        </script>",
    );
    // The test reports after two animation frames. The snapshot budget
    // can elapse before the second callback on a slow machine.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut out = logs(&mut p);
    while out.is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = e.tick(&mut p);
        out = logs(&mut p);
    }
    assert_eq!(out, vec!["p:color,p:padding-left"], "{out:?}");
}

#[test]
fn integer_interpolation_preserves_adjacent_stacking_levels() {
    let mut e = engine();
    let mut page = load(
        &mut e,
        "<!doctype html><div id=t style='position:relative'></div><script>
        const t = document.getElementById('t');
        const a = t.animate([
            { zIndex: '2147483644', order: '-2147483645' },
            { zIndex: '2147483645', order: '-2147483644' }
        ], { duration: 1000, fill: 'both' });
        a.pause();
        for (const ms of [0, 490, 500, 1000]) {
            a.currentTime = ms;
            const s = getComputedStyle(t);
            console.log(s.zIndex, s.order);
        }
        </script>",
    );
    assert_eq!(logs(&mut page), vec![
        "2147483644 -2147483645",
        "2147483644 -2147483645",
        "2147483645 -2147483644",
        "2147483645 -2147483644",
    ]);
}

#[test]
fn calc_size_interpolation_preserves_percentage_bases_and_bounds_nested_substitution() {
    let mut e = engine();
    let mut page = load(
        &mut e,
        "<!doctype html><div style='height:400px'><div id=t><div style='height:80px'></div></div></div>
        <script>
        const t = document.getElementById('t');
        function sample(from, to) {
            const a = t.animate([{ height: from }, { height: to }], { duration: 1000, fill: 'both' });
            a.pause();
            const sizes = [250, 750].map(ms => {
                a.currentTime = ms;
                return getComputedStyle(t).height;
            });
            a.cancel();
            console.log(sizes.join(','));
        }
        // An explicit percentage basis is incompatible with intrinsic sizing.
        sample('calc-size(auto, size)', 'calc-size(50%, size)');
        sample('calc-size(calc-size(calc(25% + 10px), size * 2), size)', 'calc-size(min-content, size)');
        // Percentages inside the calculation have no such restriction.
        sample('calc-size(auto, size)', 'calc-size(any, 50%)');
        sample('calc-size(calc(25% + 10px), size * 2)', 'calc-size(50%, size)');
        let nested = 'auto';
        for (let i = 0; i < 20; i++) nested = 'calc-size(' + nested + ', size / 2 + size / 2)';
        sample(nested, 'calc-size(auto, size * 3)');
        </script>",
    );
    assert_eq!(logs(&mut page), vec![
        "80px,200px", "220px,80px", "110px,170px", "215px,205px", "80px,240px"
    ]);
}

#[test]
fn system_font_keyframes_interpolate_the_size_and_switch_the_family() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
          @keyframes menu {
            from { font: italic 100 small-caps 100px/100px Ahem; }
            to { font: menu; }
          }
          #styled { animation: menu 1s linear -.25s paused both; }
        </style>
        <span id=resolver style="font: menu"></span><span id=styled></span><span id=scripted></span>
        <script>
        const system = getComputedStyle(document.getElementById('resolver'));
        const target = document.getElementById('scripted');
        const animation = target.animate([{font: 'italic 100 small-caps 100px/100px Ahem'}, {font:'menu'}],
                                         {duration:1000,fill:'both'});
        animation.pause();
        function check(s, progress) {
            const expected = 100 + (parseFloat(system.fontSize) - 100) * progress;
            const size = Math.abs(parseFloat(s.fontSize) - expected) < .001;
            const family = progress < .5 ? s.fontFamily.includes('Ahem') : s.fontFamily === system.fontFamily;
            return size && family ? 'ok' : s.fontSize + ':' + s.fontFamily;
        }
        console.log(check(getComputedStyle(document.getElementById('styled')), .25));
        console.log([0,.25,.5,.75,1].map(t => {
            animation.currentTime = 1000 * t;
            return check(getComputedStyle(target), t);
        }).join('|'));
        </script>"#);
    assert_eq!(logs(&mut p), vec!["ok", "ok|ok|ok|ok|ok"]);
}

#[test]
fn system_font_relative_sizes_use_the_parent_and_line_height_uses_the_keyframe_size() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <div style="font-size:20px"><span id=t style="font-size:12px"></span></div>
        <script>
        const t = document.getElementById('t');
        const a = t.animate([{font:'2em/150% serif'}, {font:'50%/200% monospace'}],
                            {duration:1000,fill:'both'});
        a.pause();
        const s = getComputedStyle(t);
        console.log([0,.5,1].map(p => {
            a.currentTime = p * 1000;
            return [s.fontSize,s.lineHeight,s.fontFamily].join('/');
        }).join('|'));
        </script>"#);
    assert_eq!(logs(&mut p), vec!["40px/60px/serif|25px/40px/monospace|10px/20px/monospace"]);
}

#[test]
fn system_font_calculations_and_monospace_keywords_agree_in_cascade_and_keyframes() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <div style="font-size:20px">
          <span id=t style="font-size:12px"></span>
          <span id=u style="font: calc(50% + 6px)/1.5em serif"></span>
        </div>
        <script>
        const t = document.getElementById('t'), s = getComputedStyle(t);
        const u = getComputedStyle(document.getElementById('u'));
        console.log([u.fontSize, u.lineHeight].join('/'));
        const a = t.animate([{font: 'calc(50% + 6px)/1.5em serif'}, {font:'medium/2em monospace'}],
                             {duration:1000,fill:'both'});
        a.pause();
        console.log([0,.5,1].map(p => {
            a.currentTime = p * 1000;
            return [s.fontSize,s.lineHeight].join('/');
        }).join('|'));
        </script>"#);
    assert_eq!(logs(&mut p), vec!["16px/24px", "16px/24px|14.5px/25px|13px/26px"]);
}

#[test]
fn motion_composition_adds_positions_before_interpolation_and_replaces_keywords() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
          @keyframes shift {
            from { offset-anchor: 5px 15px; offset-position: 20% 30%; }
            to { offset-anchor: 15px 25px; offset-position: 40% 50%; }
          }
          #box { offset-anchor: 10px 20px; offset-position: 30% 10%;
                 animation: shift 1s linear -.5s both paused; animation-composition: add; }
        </style>
        <div id=box></div><div id=t style="offset-anchor: auto; offset-position: 10px 30px"></div>
        <script>
        const box = getComputedStyle(document.getElementById('box'));
        console.log([box.offsetAnchor,box.offsetPosition].join('|'));
        const t = document.getElementById('t'), s = getComputedStyle(t);
        const a = t.animate([
             {offsetAnchor:'8px 12px', offsetPosition:'1px 5px',composite:'replace'},
             {offsetAnchor:'2px 6px', offsetPosition:'5px 3px',composite:'add'}
        ], {duration:1000,fill:'both'});
        a.pause(); a.currentTime=500;
        console.log([s.offsetAnchor,s.offsetPosition].join('|'));
        </script>"#);
    assert_eq!(logs(&mut p), vec!["20px 40px|60% 50%", "5px 9px|8px 19px"]);
}

#[test]
fn motion_composition_requires_compatible_rays_and_coordinate_boxes() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <div id=t style="offset-path: ray(30deg sides at 10px 20px) padding-box"></div>
        <script>
        const t = document.getElementById('t'), s = getComputedStyle(t);
        function sample(value) {
            const a = t.animate({offsetPath:[value,value]}, {duration:1000,composite:'accumulate'});
            a.pause(); a.currentTime=500;
            const result = s.offsetPath;
            a.cancel();
            return result;
        }
        console.log(sample('ray(40deg sides at 20px 30px) padding-box'));
        console.log(sample('ray(40deg sides at 20px 30px)'));
        console.log(sample('ray(40deg sides contain at 20px 30px) padding-box'));
        console.log(sample('ray(40deg sides) padding-box'));
        </script>"#);
    assert_eq!(logs(&mut p), vec![
        "ray(70deg sides at 30px 50px) padding-box",
        "ray(40deg sides at 20px 30px)",
        "ray(40deg sides contain at 20px 30px) padding-box",
        "ray(40deg sides) padding-box",
    ]);
}

#[test]
fn size_limits_never_interpolate_below_zero() {
    // CSS Values 4 §interpolation / Sizing 3: the range of the sizes is [0, inf), so an
    // easing overshoot before the start clamps at zero.
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><div id=t></div><script>
        const t = document.getElementById('t');
        for (const prop of ['minWidth', 'maxWidth', 'minHeight', 'maxHeight']) {
          const a = t.animate([{ [prop]: '0px' }, { [prop]: '100px' }], { duration: 1000, fill: 'both', easing: 'cubic-bezier(0, -5, 1, 1)' });
          a.pause();
          a.currentTime = 28;
          const c = getComputedStyle(t)[prop];
          a.cancel();
          console.log(prop + ' ' + c);
        }
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["minWidth 0px", "maxWidth 0px", "minHeight 0px", "maxHeight 0px"]);
}

#[test]
fn css_animations_run_on_pseudo_elements() {
    // CSS Pseudo 4: ::marker, ::before and ::after animate; only the
    // properties that apply to ::marker do (opacity does not).
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
         @keyframes c { from { color: rgb(0, 100, 200); opacity: .2 } to { color: rgb(200, 0, 100); opacity: .8 } }
         #m::marker { animation: c 2s -1s paused linear }
         #b::before { content: ''; display: inline-block; width: 4px; height: 4px; animation: c 2s -1s paused linear }
         </style><ul><li id=m>x</li></ul><div id=b></div><script>
         const cs = (id, p) => getComputedStyle(document.getElementById(id), p);
         console.log([cs('m', '::marker').color, cs('m', '::marker').opacity, cs('b', '::before').color, cs('b', '::before').opacity].join('|'));
         </script>",
    );
    assert_eq!(logs(&mut p), vec!["rgb(100, 50, 150)|1|rgb(100, 50, 150)|0.5"]);
}

#[test]
fn css_transitions_run_on_pseudo_elements() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
         #t::before { content: ''; display: inline-block; width: 4px; height: 4px; color: rgb(0, 0, 0); transition: color 60s -30s linear }
         #t.go::before { color: rgb(100, 200, 50) }
         </style><div id=t></div>",
    );
    let js = "const t = document.getElementById('t'); getComputedStyle(t, '::before').color; t.classList.add('go'); getComputedStyle(t, '::before').color";
    assert_eq!(e.eval_in_page(&mut p, js).trim_matches('\''), "rgb(50, 100, 25)");
}

#[test]
fn running_pseudo_element_animation_follows_edits_of_its_keyframes_rule() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style id=s>@keyframes a { from {} to {} } li::marker { animation: a 2s -1s paused linear }</style>
         <ul><li id=t>x</li></ul><script>
         const cs = getComputedStyle(document.getElementById('t'), '::marker');
         const rule = document.getElementById('s').sheet.cssRules[0];
         const out = [cs.letterSpacing];
         rule.cssRules[0].style.setProperty('letter-spacing', '0px');
         rule.cssRules[1].style.setProperty('letter-spacing', '20px');
         out.push(cs.letterSpacing);
         rule.cssRules[1].style.setProperty('letter-spacing', '40px');
         out.push(cs.letterSpacing);
         console.log(out.join('|'));
         </script>",
    );
    assert_eq!(logs(&mut p), vec!["normal|10px|20px"]);
}

#[test]
fn first_letter_animates_only_the_properties_that_apply_to_it() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>
         @keyframes c { from { color: rgb(0, 100, 200); transform: translateX(0) } to { color: rgb(200, 0, 100); transform: translateX(100px) } }
         #t::first-letter { animation: c 2s -1s paused linear }
         </style><p id=t>hello</p><script>
         const c = getComputedStyle(document.getElementById('t'), '::first-letter');
         console.log(c.color + '|' + c.transform);
         </script>",
    );
    assert_eq!(logs(&mut p), vec!["rgb(100, 50, 150)|none"]);
}

#[test]
fn lists_longer_than_the_properties_or_names_start_nothing() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>@keyframes k { to { left: 9px } }
        #t { opacity: 1; width: 10px; transition: opacity 60s; transition-delay: 0s, 0s; animation-duration: 40s, 50s; animation-name: k }</style><div id=t></div><script>
        const t = document.getElementById('t'), s = getComputedStyle(t);
        s.opacity;
        t.style.opacity = 0;
        t.style.width = '20px';
        console.log(t.getAnimations().map((a) => (a.transitionProperty || a.animationName) + ' ' + a.effect.getTiming().duration).sort().join());
        console.log([s.width, s.transitionProperty, s.transitionDelay, s.animationName, s.animationDuration].join('|'));
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["k 40000,opacity 60000", "20px|opacity|0s, 0s|k|40s, 50s"]);
}

/// A page with `keyframes`, elements of class `t` that hold their first
/// keyframe, and `script`, which logs.
fn held(css: &str, body: &str, script: &str) -> Vec<String> {
    let mut e = engine();
    let mut p = load(&mut e, &format!("<!doctype html><style>.t {{ width: 10px; animation-duration: 100s; animation-play-state: paused }} {css}</style>{body}<script>const $ = (i) => document.getElementById(i), cs = (i, p, q) => getComputedStyle($(i), q)[p]; {script}</script>"));
    logs(&mut p)
}

#[test]
fn keyframes_take_the_custom_properties_of_the_element() {
    let out = held(
        ":root { --w: 80px; --o: .25; --c: rgb(1, 2, 3); --deep: var(--w); --b: 3px solid rgb(4, 5, 6); --bad: solid }
        @keyframes w { from, to { width: var(--w) } } @keyframes own { from, to { width: var(--own) } } @keyframes deep { from, to { width: calc(var(--deep) * 2) } }
        @keyframes fall { from, to { width: var(--none, 70px) } } @keyframes o { from, to { opacity: var(--o) } } @keyframes c { from, to { color: var(--c); border: var(--b) } }
        @keyframes tr { from, to { transform: translateX(var(--w)) scale(var(--o)) } } @keyframes inv { from, to { width: var(--bad); color: var(--none) } }
        @keyframes same { from, to { --k: 33px; width: var(--k) } }
        #c { border: 1px solid } #inv { color: rgb(9, 9, 9) } #own { --own: 50px }",
        "<div style='color: rgb(7, 7, 7)'>
        <div class=t id=w style='animation-name: w'></div><div class=t id=own style='animation-name: own'></div><div class=t id=deep style='animation-name: deep'></div>
        <div class=t id=fall style='animation-name: fall'></div><div class=t id=o style='animation-name: o'></div><div class=t id=c style='animation-name: c'></div>
        <div class=t id=tr style='animation-name: tr'></div><div class=t id=inv style='animation-name: inv'></div><div class=t id=same style='animation-name: same'></div>
        <div style='--w: 90px'><div class=t id=inh style='animation: 100s w paused'></div></div></div>",
        "console.log(['w', 'own', 'deep', 'fall', 'same', 'inh'].map((i) => cs(i, 'width')).join());
        console.log([cs('o', 'opacity'), cs('c', 'color'), cs('c', 'borderTop'), cs('tr', 'transform')].join('|'));
        console.log(cs('inv', 'color') + '|' + (cs('inv', 'width') === cs('inv', 'width') && cs('inv', 'width') !== '10px'));
        console.log($('w').getAnimations()[0].effect.getKeyframes().map((k) => k.width).join());",
    );
    assert_eq!(out, vec![
        "80px,50px,160px,70px,33px,90px",
        "0.25|rgb(1, 2, 3)|3px solid rgb(4, 5, 6)|matrix(0.25, 0, 0, 0.25, 80, 0)",
        "rgb(7, 7, 7)|true",
        "80px,80px",
    ]);
}

#[test]
fn keyframes_follow_a_custom_property_that_changes() {
    let out = held(
        "@keyframes w { from, to { width: var(--w); border-left: var(--w) solid } } #p { --w: 20px } #a { animation-name: w } #q::before { content: ''; display: block; border-left: 1px solid }",
        "<div id=p><div class=t id=a></div><div id=q></div></div>",
        "const all = () => [cs('a', 'width'), cs('q', 'borderLeftWidth', '::before')].join();
        const style = document.createElement('style'); style.textContent = '#q::before { animation: 100s w paused }'; document.head.append(style);
        const first = $('a').getAnimations()[0];
        console.log(all());
        $('p').style.setProperty('--w', '30px'); console.log(all());
        $('a').style.setProperty('--w', '40px'); console.log(all());
        $('a').style.setProperty('--other', '1'); console.log(all());
        console.log(first === $('a').getAnimations()[0]);",
    );
    assert_eq!(out, vec!["20px,20px", "30px,30px", "40px,30px", "40px,30px", "true"]);
}

#[test]
fn script_keyframes_and_registered_properties_take_custom_properties() {
    let out = held(
        "@property --r { syntax: '<length>'; inherits: true; initial-value: 0px }
        @keyframes r { from { --r: 10px } to { --r: var(--end) } } @keyframes both { from { --r: 10px; width: var(--r) } to { --r: 30px; width: var(--r) } }
        .t { animation-timing-function: linear } #r { --end: 50px; animation-name: r; margin-left: var(--r) } #both { animation-name: both } #t { transition: opacity 100s linear; opacity: 0 }",
        "<div class=t id=r></div><div class=t id=both></div><div class=t id=s style='--w: 60px'></div><div class=t id=t style='--w: 5px'></div>",
        "for (const i of ['r', 'both']) $(i).getAnimations()[0].currentTime = 50000;
        const a = $('s').animate({ width: ['var(--w)', 'var(--w)'], opacity: ['var(--none, 0.5)', 'var(--none, 0.5)'] }, { duration: 1000, fill: 'both' }); a.pause();
        cs('t', 'opacity'); $('t').style.opacity = 1; cs('t', 'opacity');
        $('t').animate({ width: ['var(--w)', 'var(--w)'] }, { duration: 1000, fill: 'both' }).pause();
        const tr = $('t').getAnimations().find((x) => x.transitionProperty); tr.pause(); tr.currentTime = 25000;
        console.log([cs('r', 'marginLeft'), cs('both', 'width'), cs('s', 'width'), cs('s', 'opacity'), cs('t', 'width'), cs('t', 'opacity')].join());
        $('s').style.setProperty('--w', '61px'); console.log(cs('s', 'width'));",
    );
    assert_eq!(out, vec!["30px,20px,60px,0.5,5px,0.25", "61px"]);
}

#[test]
fn a_keyframe_sets_the_timing_function_towards_the_next_one() {
    let out = held(
        "@keyframes k { 0% { left: 0px; animation-timing-function: step-end } 50% { left: 100px } 100% { left: 200px; animation-timing-function: step-end } }
        .t { position: relative; animation-timing-function: linear } #k { animation-name: k }",
        "<div class=t id=k></div>",
        "const at = (i, t) => { $(i).getAnimations()[0].currentTime = t * 1000; return cs(i, 'left'); };
        console.log([at('k', 25), at('k', 49), at('k', 75)].join());",
    );
    assert_eq!(out, vec!["0px,0px,150px"]);
}

#[test]
fn timing_functions_of_keyframes_apply_per_property_and_interval() {
    let out = held(
        "@keyframes gap { 0% { left: 0px; top: 0px; animation-timing-function: step-end } 50% { top: 100px; animation-timing-function: linear } 100% { left: 100px; top: 200px } }
        @keyframes implicit { 50% { left: 100px; animation-timing-function: step-end } }
        @keyframes last { from { left: 0px } to { left: 100px; animation-timing-function: step-end } }
        .t { position: relative; left: 0px; animation-timing-function: linear } #back { animation-direction: reverse }",
        "<div class=t id=gap style='animation-name: gap'></div><div class=t id=imp style='animation-name: implicit'></div><div class=t id=last style='animation-name: last'></div><div class=t id=back style='animation-name: gap'></div>",
        "const at = (i, t, p) => { $(i).getAnimations()[0].currentTime = t * 1000; return cs(i, p); };
        // (left has one interval, from 0% to 100%; top has two.)
        console.log([at('gap', 25, 'left'), at('gap', 75, 'left'), at('gap', 25, 'top'), at('gap', 75, 'top')].join());
        // (Until 50% the implicit keyframe has the animation's function.)
        console.log([at('imp', 25, 'left'), at('imp', 75, 'left'), at('last', 25, 'left')].join());
        console.log([at('back', 75, 'top'), at('back', 25, 'top')].join());",
    );
    assert_eq!(out, vec!["0px,0px,0px,150px", "50px,100px,25px", "0px,150px"]);
}

#[test]
fn a_keyframe_timing_function_with_a_custom_property_is_the_animations() {
    let out = held(
        "@keyframes v { 0% { left: 0px; animation-timing-function: var(--e) } 100% { left: 100px } }
        .t { position: relative; animation-timing-function: linear; animation-name: v } #v { --e: steps(2, end) }",
        "<div class=t id=v></div>",
        "const at = (i, t) => { $(i).getAnimations()[0].currentTime = t * 1000; return cs(i, 'left'); };
        console.log([at('v', 25), at('v', 75), $('v').getAnimations()[0].effect.getKeyframes()[0].easing].join());",
    );
    // (As in the other browsers.)
    assert_eq!(out, vec!["25px,75px,linear"]);
}

/// Random changes of custom properties, classes, parents and sheets under
/// held animations give the styles of the same page loaded afresh.
#[test]
fn keyframes_with_custom_properties_match_a_fresh_page_after_any_change() {
    let sheet = "@property --r { syntax: '<length>'; inherits: true; initial-value: 1px }
        @keyframes a { from { width: var(--w); margin-left: 1em } to { width: calc(var(--w) * 3); margin-left: var(--m, 2em) } }
        @keyframes b { from { color: var(--c); font-size: var(--f) } 40% { transform: translateX(var(--w)); animation-timing-function: var(--e, step-end) } to { color: rgb(200, 0, 0); font-size: 30px; padding-top: 1em } }
        @keyframes c { from { --r: 2px; height: var(--r) } to { --r: var(--w); height: calc(var(--r) + 1px) } }
        @keyframes d { from, to { --own: var(--w); border-left: var(--own) solid var(--c); opacity: var(--o, .5) } }
        div { --w: 10px; --c: rgb(0, 0, 200); --f: 12px } p { text-indent: var(--own, 1px) } section { --w: 7px } p { margin: 0 }
        .big { --w: 40px; font-size: 24px } .green { --c: rgb(0, 100, 0); --f: 2em } .m { --m: 5px; --e: linear } .o { --o: .75 } .r { --r: 9px }
        p { animation: 100s linear -30s paused } p:nth-of-type(3n) { animation-delay: -70s }
        .a { animation-name: a } .b { animation-name: b } .c { animation-name: c } .d { animation-name: d } .ab { animation-name: a, b } .cd::before { content: 'x'; display: block; animation: d 100s linear -50s paused, a 100s linear -20s paused }";
    let kinds = ["a", "b", "c", "d", "ab", "cd"];
    let mut body = String::from("<style id=s></style><div id=x0><section id=x1></section><section id=x2></section></div><div id=x3></div>");
    let boxes = ["x0", "x1", "x2", "x3"];
    let mut place = String::new();
    for i in 0..12 {
        place.push_str(&format!("{{ const p = document.createElement('p'); p.id = 'p{i}'; p.className = '{}'; $('{}').append(p); }}", kinds[i % 6], boxes[i % 4]));
    }
    body.push_str(&format!("<script>const $ = (i) => document.getElementById(i); if (!$('p0')) {{ {place} }}
        const seen = ['width', 'height', 'marginLeft', 'paddingTop', 'color', 'fontSize', 'transform', 'borderLeft', 'opacity', 'textIndent', '--w', '--r', '--own'];
        window.all = () => [...document.querySelectorAll('div, section, p')].flatMap((n) => [null, '::before'].map((q) => {{ const s = getComputedStyle(n, q); return n.id + (q || '') + ':' + seen.map((k) => k[0] === '-' ? s.getPropertyValue(k) : s[k]).join('/'); }})).join('\\n');</script>"));
    // Held, and then running, but so slowly that no value moves in the test.
    let slow = sheet.replace("100s", "1e12s").replace("-30s", "-3e11s").replace("-70s", "-7e11s").replace("-50s", "-5e11s").replace("-20s", "-2e11s").replace(" paused", "");
    assert!(!slow.contains("paused"));
    let page = |body: &str, running: bool| format!("<!doctype html><html><head><style>{}</style></head><body>{body}</body></html>", if running { &slow } else { sheet });
    let mut seed = 0x2545_f491u32;
    let mut rnd = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let ask = |e: &Engine, p: &mut Page, js: &str| {
        logs(p);
        e.eval_in_page(p, &format!("console.log({js}); 0"));
        logs(p).pop().unwrap()
    };
    for round in 0..6 {
        let mut e = engine();
        let running = round % 2 == 1;
        let mut p = load(&mut e, &page(&body, running));
        let mut done = Vec::new();
        for step in 0..25 {
            let target = if rnd(3) == 0 { boxes[rnd(4) as usize].to_string() } else { format!("p{}", rnd(12)) };
            let op = match rnd(7) {
                0 | 1 => format!("$('{target}').style.setProperty('{}', '{}')", ["--w", "--r", "--m"][rnd(3) as usize], ["3px", "21px", "2em"][rnd(3) as usize]),
                2 => format!("$('{target}').style.removeProperty('--w')"),
                3 | 4 => format!("$('{target}').classList.toggle('{}')", ["big", "green", "m", "o", "r"][rnd(5) as usize]),
                5 => format!("$('{}').append($('p{}'))", boxes[rnd(4) as usize], rnd(12)),
                _ => format!("$('s').textContent = '{}'", ["", "div {{ --w: 15px }}", "p {{ font-size: 18px; --c: rgb(9, 9, 9) }}", "section {{ --f: 3em; --own: 8px }}"][rnd(4) as usize].replace("{{", "{").replace("}}", "}")),
            };
            e.eval_in_page(&mut p, &format!("{op}; 0"));
            done.push(op);
            if running {
                e.tick(&mut p);
                e.update_rendering(&mut p);
            }
            if rnd(3) == 0 {
                continue;
            }
            let live = ask(&e, &mut p, "all()");
            let html = ask(&e, &mut p, "document.body.innerHTML.replace(/<script>[^]*<\\/script>/, '')");
            let script = &body[body.find("<script>").unwrap()..];
            let mut f = engine();
            let mut q = load(&mut f, &page(&format!("{html}{script}"), running));
            let fresh = ask(&f, &mut q, "all()");
            assert!(live.contains("p11"), "{live}");
            for (a, b) in live.lines().zip(fresh.lines()) {
                assert_eq!(a, b, "round {round} step {step} after {done:#?}");
            }
            assert_eq!(live.lines().count(), fresh.lines().count());
        }
    }
}

#[test]
fn an_animated_border_style_brings_its_width() {
    let out = held(
        "@keyframes on { from, to { border: 3px solid red } } @keyframes off { from, to { border-style: none } } #on { animation-name: on } #off { border: 4px solid; animation-name: off }",
        "<div class=t id=on></div><div class=t id=off></div>",
        "console.log([cs('on', 'borderTopWidth'), $('on').offsetWidth, cs('off', 'borderTopWidth'), $('off').offsetWidth].join());",
    );
    assert_eq!(out, vec!["3px,16,0px,10"]);
}

#[test]
fn unregistered_custom_properties_animate_discretely() {
    let out = held(
        "@keyframes two { from { --v: blue } to { --v: green } } @keyframes to { to { --v: green } }
        @keyframes gone { 50% { --v: initial } 100% { --v: 100px } } @keyframes chain { from, to { --v: var(--u) } } @keyframes back { from, to { --v: revert } }
        .t { --v: red; color: var(--v); animation-timing-function: linear } .t i { color: var(--v); text-indent: 1px } #gone { --v: 50px; width: var(--v) }
        #hold { --v: red !important } #pseudo::before { content: 'x'; color: var(--v) }",
        "<div class=t id=two style='animation-name: two'><i id=kid></i></div><div class=t id=to style='animation-name: to'><i id=late></i></div>
        <section style='width: 200px'><div class=t id=gone style='animation-name: gone'></div></section>
        <div class=t id=chain style='--u: rgb(1, 2, 3); animation-name: chain'></div><div class=t id=back style='animation-name: back'></div>
        <div class=t id=hold style='animation-name: two'></div><div class=t id=pseudo style='animation-name: two'></div>",
        "const at = (i, t, ...of) => { $(i).getAnimations()[0].currentTime = t * 1000; return of.map(([n, p, q]) => p[0] === '-' ? getComputedStyle($(n)).getPropertyValue(p) : getComputedStyle($(n), q)[p]).join('/'); };
        const all = (i, kid) => [25, 75].map((t) => at(i, t, [i, '--v'], [i, 'color'], [kid, 'color'])).join(' ');
        console.log(all('two', 'kid'));
        console.log(all('to', 'late'));
        console.log([0, 24, 25, 74, 75].map((t) => at('gone', t, ['gone', 'width'])).join(' ') + ' [' + at('gone', 50, ['gone', '--v']) + ']');
        console.log(at('chain', 10, ['chain', '--v'], ['chain', 'color']), at('back', 10, ['back', '--v']), at('hold', 10, ['hold', '--v'], ['hold', 'color']), at('pseudo', 90, ['pseudo', 'color', '::before']));
        $('chain').style.setProperty('--u', 'rgb(4, 5, 6)');
        console.log(cs('chain', 'color'));
        for (const i of ['two', 'to']) $(i).style.animationName = 'none';
        console.log(cs('two', 'color'), cs('kid', 'color'), cs('late', 'color'));",
    );
    assert_eq!(out, vec![
        "blue/rgb(0, 0, 255)/rgb(0, 0, 255) green/rgb(0, 128, 0)/rgb(0, 128, 0)",
        "red/rgb(255, 0, 0)/rgb(255, 0, 0) green/rgb(0, 128, 0)/rgb(0, 128, 0)",
        "50px 50px 200px 200px 100px []",
        "rgb(1, 2, 3)/rgb(1, 2, 3) red red/rgb(255, 0, 0) rgb(0, 128, 0)",
        "rgb(4, 5, 6)",
        "rgb(255, 0, 0) rgb(255, 0, 0) rgb(255, 0, 0)",
    ]);
}

#[test]
fn script_animations_take_unregistered_custom_properties() {
    let out = held(
        "#a { --v: 5px; width: var(--v) }",
        "<div id=a></div>",
        "const a = $('a').animate([{ '--v': '10px' }, { '--v': '20px' }], { duration: 1000, fill: 'both' }); a.pause();
        const at = (t) => { a.currentTime = t; return cs('a', 'width'); };
        console.log([at(0), at(400), at(600), at(1000)].join());
        const b = $('a').animate({ '--v': 'calc(var(--w) * 2)' }, { duration: 1000, fill: 'both' }); b.pause(); b.currentTime = 900;
        $('a').style.setProperty('--w', '7px');
        console.log(cs('a', 'width'));
        a.cancel(); b.cancel();
        console.log(cs('a', 'width'), getComputedStyle($('a')).getPropertyValue('--v'));",
    );
    assert_eq!(out, vec!["10px,10px,20px,20px", "14px", "5px 5px"]);
}

/// A running animation whose custom properties keep their values does not
/// change the page on every frame.
#[test]
fn unchanged_custom_properties_of_a_running_animation_change_nothing() {
    for (keyframes, moves) in [("from { --v: 10px } to { --v: 20px }", false), ("from { height: 10px } to { height: 1e9px }", true)] {
        let mut e = engine();
        let mut p = load(&mut e, &format!("<!doctype html><style>@keyframes k {{ {keyframes} }} div {{ animation: k 1e6s linear; width: var(--v) }}</style><div></div>"));
        let mut changed = 0;
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            changed += usize::from(e.tick(&mut p).relayout);
            e.update_rendering(&mut p);
        }
        assert_eq!(changed > 1, moves, "{keyframes}: {changed}");
    }
}

#[test]
fn a_pseudo_element_has_the_used_size_of_its_box() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>body { margin: 0 } #a { width: 200px; padding: 10px; position: relative }
        #a::before { content: ''; display: block; width: 50%; height: 30px; padding: 5% 3px; margin-left: auto; border: 2px solid }
        #a::after { content: ''; position: absolute; box-sizing: border-box; left: 10%; right: 20px; padding: 0 4px; height: 25% }
        #b::before { content: 'x' } #b::after { content: none; width: 50%; margin-left: 10% }
        #c { zoom: 2 } #c::before { content: ''; display: block; width: 40px; height: 1px } #d { height: 40px; writing-mode: vertical-rl } #d::before { content: ''; display: block; inline-size: 50%; block-size: 7px }</style>
        <div id=a></div><div id=b></div><div id=c></div><div id=d></div><script>
        const of = (i, q, ...p) => { const s = getComputedStyle(document.getElementById(i), q); return p.map((k) => s[k]).join(); };
        console.log(of('a', '::before', 'width', 'height', 'paddingTop', 'marginLeft', 'inlineSize'));
        console.log(of('a', '::after', 'width', 'height', 'left', 'right', 'top'));
        console.log(of('b', '::before', 'width', 'height'), of('b', '::after', 'width', 'height', 'marginLeft'));
        console.log(of('c', '::before', 'width', 'height'), of('d', '::before', 'inlineSize', 'width'));
        document.body.append(Object.assign(document.createElement('p'), { id: 'e', style: 'width: 9px; position: relative; display: flex; color: red' }));
        console.log(of('e', '::before', 'width', 'position', 'display', 'color', 'content'));
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["100px,30px,10px,90px,100px", "178px,18.5px,22px,20px,64px", "auto,auto 50%,auto,10%", "40px,1px 20px,7px", "auto,static,block,rgb(255, 0, 0),none"]);
}

#[test]
fn a_pseudo_element_without_a_box_resolves_random_and_attr() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>#a::before { scale: random(2, 300); width: attr(data-w px); --r: random(5, 6); height: calc(var(--r) * 1px) }</style><div id=a data-w=7></div><script>
        const s = getComputedStyle(document.getElementById('a'), '::before'), v = parseFloat(s.scale), h = parseFloat(s.height);
        console.log(v >= 2 && v <= 300, s.width, h >= 5 && h <= 6);</script>",
    );
    assert_eq!(logs(&mut p), vec!["true 7px true"]);
}

#[test]
fn keyframes_list_the_registered_custom_properties_only() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>@property --n { syntax: '<number>'; inherits: false; initial-value: 0 } @keyframes k { to { --n: 2; --v: 3; color: red } } div { animation: k 9s }</style><div></div><script>
        console.log(document.querySelector('div').getAnimations()[0].effect.getKeyframes().map((k) => Object.keys(k).filter((n) => n.startsWith('--') || n === 'color').sort().join()).join(' '));</script>",
    );
    assert_eq!(logs(&mut p), vec!["--n,color --n,color"]);
}

#[test]
fn a_string_names_the_keyframes_called_none() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>@keyframes \"none\" { from, to { width: 7px } } #a { animation: \"none\" 9s } #b { animation: none 9s; width: 3px }</style><div id=a></div><div id=b></div><script>
        const of = (i) => { const n = document.getElementById(i); return [getComputedStyle(n).width, getComputedStyle(n).animationName, n.getAnimations().map((a) => a.animationName)].join(); };
        console.log(of('a'), of('b'));</script>",
    );
    assert_eq!(logs(&mut p), vec!["7px,\"none\",none 3px,none,"]);
}

#[test]
fn text_size_adjust_interpolates_and_color_scheme_flips() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><div id=a></div><script>
        const n = document.getElementById('a');
        const at = (k, from, to, t) => { const a = n.animate({ [k]: [from, to] }, 1000); a.pause(); a.currentTime = t; const v = getComputedStyle(n)[k]; a.cancel(); return v; };
        console.log(at('textSizeAdjust', '60%', '50%', 300), at('textSizeAdjust', 'auto', '50%', 300), at('colorScheme', 'normal', 'dark', 600), at('forcedColorAdjust', 'auto', 'none', 400));</script>",
    );
    assert_eq!(logs(&mut p), vec!["57% auto dark auto"]);
}

#[test]
fn a_backdrop_animates_again_each_time_its_dialog_is_shown() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>dialog[open]::backdrop { animation: fade 100s } @keyframes fade { from { opacity: 0 } }</style><dialog id=d>x</dialog><script>
        const d = document.getElementById('d');
        const count = () => d.getAnimations({ subtree: true }).length;
        d.showModal(); const first = count(); d.close(); const closed = count();
        setTimeout(() => { d.showModal(); console.log(first, closed, count()); }, 20);</script>",
    );
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(200));
    assert_eq!(logs(&mut p), vec!["1 0 1"]);
}

#[test]
fn elements_below_inherit_the_animated_color_and_visibility() {
    let out = held(
        "@keyframes c { to { color: rgb(100, 0, 0) } } @keyframes v { from, to { visibility: visible } }
        #c { color: rgb(0, 0, 0); animation: c 100s linear -50s paused } #v { visibility: hidden; animation-name: v } .own { color: rgb(1, 2, 3) }",
        "<div class=t id=c><div><p id=deep>x </p><b id=edge style='border-bottom: 1px solid'>y</b></div><p class=own id=own>z</p></div>
        <div class=t id=v><p id=seen>x</p></div>",
        "const all = () => console.log([cs('c', 'color'), cs('deep', 'color'), cs('edge', 'borderBottomColor'), cs('own', 'color'), cs('seen', 'visibility')].join('|'));
        all();
        const a = $('c').getAnimations()[0];
        a.currentTime = 100000; all(); // over, and nothing fills
        a.currentTime = 25000; all(); // 75 s in, with the delay
        $('deep').textContent = 'new'; $('deep').append(document.createElement('i')); all(); console.log(getComputedStyle($('deep').lastChild).color);
        a.cancel(); $('v').style.animation = 'none'; console.log([cs('c', 'color'), cs('deep', 'color'), cs('seen', 'visibility')].join('|'));",
    );
    assert_eq!(out, vec![
        "rgb(50, 0, 0)|rgb(50, 0, 0)|rgb(50, 0, 0)|rgb(1, 2, 3)|visible",
        "rgb(0, 0, 0)|rgb(0, 0, 0)|rgb(0, 0, 0)|rgb(1, 2, 3)|visible",
        "rgb(75, 0, 0)|rgb(75, 0, 0)|rgb(75, 0, 0)|rgb(1, 2, 3)|visible",
        "rgb(75, 0, 0)|rgb(75, 0, 0)|rgb(75, 0, 0)|rgb(1, 2, 3)|visible",
        "rgb(75, 0, 0)",
        "rgb(0, 0, 0)|rgb(0, 0, 0)|hidden",
    ]);
}

#[test]
fn animated_colors_keep_their_space_and_visibility_its_collapse() {
    let out = held(
        "@keyframes c { from { color: rgb(0 0 0) } to { color: color(srgb 1 1 1) } } @keyframes v { from { visibility: collapse } to { visibility: hidden } }
        #c { color: rgb(9, 9, 9); animation: c 100s linear -30s paused } #v { animation: v 100s linear -30s paused }",
        "<div class=t id=c><p id=deep>x</p></div><div class=t id=v><p id=seen>x</p></div>",
        "const oklab = (id) => /^oklab\\(0\\.(3|29999|30000)/.test(cs(id, 'color'));
        console.log([oklab('c'), oklab('deep'), cs('v', 'visibility'), cs('seen', 'visibility')].join('|') + (oklab('c') ? '' : cs('c', 'color')));",
    );
    assert_eq!(out, vec!["true|true|collapse|collapse"]);
}

#[test]
fn an_animated_length_does_not_pass_the_largest_one() {
    let out = held(
        "#a { position: absolute; left: 0 }",
        "<div class=t id=a></div>",
        "const a = $('a').animate({ left: ['0px', 'calc(infinity * 1px)'] }, { duration: 100, easing: 'cubic-bezier(0, 1.25, 1, 1.25)', fill: 'both' }); a.pause(); a.currentTime = 50;
        console.log(cs('a', 'left'));",
    );
    assert_eq!(out, vec!["1000000000px"]);
}
