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
