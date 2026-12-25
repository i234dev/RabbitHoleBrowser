//! Web Animations: script animations (`Element.animate`) and the
//! `CSSAnimation` / `CSSTransition` objects of CSS animations render and
//! reach computed styles.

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

/// Console lines logged by the page.
fn logs(page: &mut Page) -> Vec<String> {
    page.take_console().into_iter().map(|(_, m)| m).collect()
}

/// RGB of the frame pixel at (x, y).
fn rgb(e: &Engine, page: &Page, x: u32, y: u32) -> (u8, u8, u8) {
    let f = e.snapshot(page);
    let i = ((y * f.width + x) * 4) as usize;
    (f.rgba[i], f.rgba[i + 1], f.rgba[i + 2])
}

const BOX: &str = "<!doctype html><style>body { margin: 0 } #t { width: 100px; height: 100px; background: green }</style><div id=t></div>";

#[test]
fn css_animation_resolves_shadow_keyframe_functions_for_the_target() {
    let mut e = engine();
    let mut p = load(&mut e, r#"
        <!doctype html>
        <style>
            @function --start() { result: 400px; }
            @keyframes scoped { from { width: 400px } to { width: 500px } }
        </style>
        <div id=host>
            <template shadowrootmode=open>
                <style>
                    @function --start() returns <length> { result: var(--from, 0px); }
                    @function --end() returns <length> { result: 100px; }
                    @keyframes scoped { from { width: --start(); } to { width: --end(); } }
                    :host { --from: 20px; animation: scoped 1s linear -0.5s paused; }
                    #inside { animation: scoped 1s linear -0.5s paused; }
                </style>
                <div id=inside style="--from: 10px"></div>
            </template>
        </div>
    "#);
    let result = e.eval_in_page(&mut p, r#"
        const host = document.getElementById('host');
        const inside = host.shadowRoot.getElementById('inside');
        [getComputedStyle(host).width, getComputedStyle(inside).width,
          host.getAnimations()[0].effect.getKeyframes()[0].width].join(',');
    "#);
    assert_eq!(result, "'60px,55px,20px'");
}

#[test]
fn css_animation_samples_and_exposes_keyframes_from_its_tree() {
    let mut e = engine();
    let mut p = load(&mut e, r#"
        <!doctype html>
        <style>
            @keyframes scoped { from { width: 100px } to { width: 200px } }
            #outside { animation: scoped 1s linear -0.5s paused; }
        </style>
        <div id=outside></div>
        <div id=first>
            <template shadowrootmode=open>
                <style>
                    @keyframes scoped { from { width: 0px } to { width: 100px } }
                    #inside { animation: scoped 1s linear -0.5s paused; }
                </style>
                <div id=inside></div>
                <div id=nested>
                    <template shadowrootmode=open>
                        <style>#leaf { animation: scoped 1s linear -0.5s paused; }</style>
                        <div id=leaf></div>
                    </template>
                </div>
            </template>
        </div>
        <div id=second>
            <template shadowrootmode=open>
                <style>
                    @keyframes scoped { from { width: 200px } to { width: 300px } }
                    #inside { animation: scoped 1s linear -0.5s paused; }
                </style>
                <div id=inside></div>
            </template>
        </div>
    "#);
    let actual = e.eval_in_page(&mut p, r#"
        const first = document.getElementById('first').shadowRoot;
        const second = document.getElementById('second').shadowRoot;
        const nested = first.querySelector('#nested').shadowRoot;
        const nodes = [document.getElementById('outside'), first.querySelector('#inside'),
                       nested.querySelector('#leaf'), second.querySelector('#inside')];
        nodes.map(node => {
            const width = getComputedStyle(node).width;
            const offsets = node.getAnimations()[0].effect.getKeyframes().map(frame => frame.width);
            return width + ':' + offsets.join(',');
        }).join('|');
    "#);
    assert_eq!(actual.trim_matches(|c| c == '\'' || c == '"'),
        "150px:100px,200px|50px:0px,100px|50px:0px,100px|250px:200px,300px");
}

#[test]
fn seeked_script_animation_reaches_computed_style_and_layout() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{BOX}<script>
            const t = document.getElementById('t');
            const a = t.animate([{{ width: '0px', opacity: 0 }}, {{ width: '200px', opacity: 1 }}], 1000);
            a.pause();
            a.currentTime = 250;
            const cs = getComputedStyle(t);
            console.log(cs.width, cs.opacity, t.offsetWidth, a.playState);
            a.currentTime = 750;
            console.log(cs.width, cs.opacity, t.offsetWidth);
            a.cancel();
            console.log(cs.width, cs.opacity, a.playState);
            </script>"
        ),
    );
    assert_eq!(logs(&mut p), vec!["50px 0.25 50 paused", "150px 0.75 150", "100px 1 idle"]);
}

#[test]
fn filling_animation_renders_and_commits() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{BOX}<script>
            const t = document.getElementById('t');
            const a = t.animate({{ backgroundColor: ['red', 'blue'] }}, {{ duration: 100, fill: 'forwards' }});
            a.finish();
            console.log(a.playState, getComputedStyle(t).backgroundColor);
            a.commitStyles();
            a.cancel();
            console.log(t.getAttribute('style'));
            const b = t.animate({{ opacity: [1, 0] }}, {{ duration: 1000, fill: 'both' }});
            b.pause();
            b.currentTime = 1000;
            </script>"
        ),
    );
    assert_eq!(logs(&mut p), vec!["finished rgb(0, 0, 255)", "background-color: rgb(0, 0, 255);"]);
    // opacity 0 over a blue box: white page.
    assert_eq!(rgb(&e, &p, 50, 50), (255, 255, 255));
}

#[test]
fn easing_composite_and_keyframe_offsets() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{BOX}<script>
            const t = document.getElementById('t');
            const a = t.animate([{{ marginLeft: '0px' }}, {{ marginLeft: '100px', offset: 0.5 }}, {{ marginLeft: '0px' }}], {{ duration: 1000, easing: 'steps(2)' }});
            a.pause();
            a.currentTime = 600;
            const cs = getComputedStyle(t);
            console.log(cs.marginLeft, a.effect.getComputedTiming().progress);
            const b = t.animate({{ marginLeft: ['10px', '10px'] }}, {{ duration: 1000, composite: 'add' }});
            b.pause();
            console.log(cs.marginLeft, document.getAnimations().length, t.getAnimations()[1] === b);
            </script>"
        ),
    );
    assert_eq!(logs(&mut p), vec!["100px 0.5", "110px 2 true"]);
}

#[test]
fn effect_easing_keeps_sampling_precision_after_serialization() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><div id=t></div><script>
        const t = document.getElementById('t');
        const a = t.animate({ color: ['black', 'orange'] }, {
            duration: 1000, easing: 'cubic-bezier(0, 0.2333333333333333, 1, 0.2333333333333333)',
        });
        a.pause();
        a.currentTime = 500;
        console.log(getComputedStyle(t).color, a.effect.getTiming().easing);
        a.effect.updateTiming({ easing: 'cubic-bezier(0, 1.8333333333333333, 1, 1.8333333333333333)' });
        console.log(getComputedStyle(t).color, a.effect.getComputedTiming().easing);
        </script>",
    );
    assert_eq!(logs(&mut p), vec![
        "rgb(77, 50, 0) cubic-bezier(0, 0.233333, 1, 0.233333)",
        "rgb(255, 248, 0) cubic-bezier(0, 1.833333, 1, 1.833333)",
    ]);
}

#[test]
fn css_animation_objects_control_rendering() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>@keyframes slide { from { margin-left: 0px } to { margin-left: 100px } }
         #t { width: 10px; height: 10px; animation: slide 1000s linear }</style><div id=t></div><script>
        const t = document.getElementById('t');
        const [a] = t.getAnimations();
        console.log(a instanceof CSSAnimation, a.animationName, a.effect.getKeyframes().length, t.getAnimations()[0] === a);
        a.pause();
        a.currentTime = 500000;
        console.log(getComputedStyle(t).marginLeft, a.playState);
        a.cancel();
        console.log(getComputedStyle(t).marginLeft, t.getAnimations().length);
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["true slide 2 true", "50px paused", "0px 0"]);
}

#[test]
fn replaced_filling_animations_are_removed() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{BOX}<script>
            const t = document.getElementById('t');
            const a = t.animate({{ opacity: 0.5 }}, {{ duration: 1, fill: 'forwards' }});
            const b = t.animate({{ opacity: 0.25 }}, {{ duration: 1, fill: 'forwards' }});
            a.onremove = (e) => console.log('remove', a.replaceState, e.constructor.name);
            Promise.all([a.finished, b.finished]).then(() => requestAnimationFrame(() => requestAnimationFrame(() =>
              console.log(a.replaceState, b.replaceState, getComputedStyle(t).opacity, t.getAnimations().length))));
            </script>"
        ),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut out = Vec::new();
    while std::time::Instant::now() < deadline && out.len() < 2 {
        e.tick(&mut p);
        out.extend(logs(&mut p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(out, vec!["remove removed AnimationPlaybackEvent", "removed active 0.25 1"]);
}

#[test]
fn effects_on_elements_inserted_by_the_script_apply() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><body><script>
        const d = document.createElement('div');
        document.body.appendChild(d);
        const a = d.animate([{ width: '0px' }, { width: '100px', easing: 'steps(2, start)' }, { width: '200px' }], { duration: 2000, fill: 'forwards' });
        const out = [];
        for (const t of [0, 999, 1100, 2000]) { a.currentTime = t; out.push(getComputedStyle(d).width); }
        console.log(out.join(' '));
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["0px 99.9px 150px 200px"]);
}

#[test]
fn commit_styles_of_new_elements_and_finished_effects() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><body><script>
        const mk = () => document.body.appendChild(document.createElement('div'));
        const d = mk();
        d.style.marginLeft = '10px';
        const a = d.animate({ opacity: [0.2, 0.7] }, 1000);
        a.currentTime = 500;
        a.commitStyles();
        a.cancel();
        const d2 = mk();
        d2.style.opacity = '0.1';
        const b = d2.animate({ opacity: [0.5, 1] }, { duration: 1 });
        b.playbackRate = -1;
        b.finish();
        b.commitStyles();
        console.log(getComputedStyle(d).opacity, getComputedStyle(d2).opacity);
        </script>",
    );
    assert_eq!(logs(&mut p), vec!["0.45 0.5"]);
}

#[test]
fn committing_animated_border_color_delivers_the_inline_style_reaction() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html><body><script>
        const trace = [];
        class XAnimated extends HTMLElement {
            static observedAttributes = ['style'];
            attributeChangedCallback(name, old, value) { trace.push(`${name}:${old}:${value}`); }
        }
        customElements.define('x-animated-test', XAnimated);
        const el = document.body.appendChild(document.createElement('x-animated-test'));
        const animation = el.animate([{borderColor: 'blue'}], {duration: 100, fill: 'both'});
        animation.finish();
        animation.commitStyles();
        animation.cancel();
        console.log(getComputedStyle(el).borderTopColor, getComputedStyle(el).borderColor);
        console.log(trace.join('|'));
    </script>"#);
    assert_eq!(logs(&mut p), ["rgb(0, 0, 255) rgb(0, 0, 255)", "style:null:border-color: rgb(0, 0, 255);"]);
}

#[test]
fn css_animations_set_by_scripts_are_listed() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>@keyframes move { to { margin-left: 100px } }</style><body><script>
        const d = document.body.appendChild(document.createElement('div'));
        d.style.animation = 'move 100s -50s linear';
        const [a] = d.getAnimations();
        console.log(a && a.animationName, a && a.effect.getComputedTiming().delay, getComputedStyle(d).marginLeft);
        const d2 = document.createElement('div');
        d2.setAttribute('style', 'animation: move 100s');
        document.body.appendChild(d2);
        console.log(d2.getAnimations().length, document.getAnimations().length);
        const finished = a.finished;
        d.style.animation = '';
        getComputedStyle(d).marginLeft;
        finished.catch((e) => console.log('rejected', e.name, a.playState, a.finished !== finished));
        </script>",
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut out = logs(&mut p);
    while std::time::Instant::now() < deadline && out.len() < 2 {
        e.tick(&mut p);
        out.extend(logs(&mut p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(out, vec!["move -50000 50px", "1 2", "rejected AbortError idle true"]);
}

#[test]
fn discrete_alignment_keeps_modifiers_and_switches_at_half_progress() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <div id=t style="display:grid;align-items:safe center"></div><script>
        const t = document.querySelector('#t'), cs = getComputedStyle(t);
        console.log(cs.alignItems);
        t.style.transition = 'align-items 1s linear allow-discrete';
        t.style.alignItems = 'last baseline';
        const a = t.getAnimations()[0];
        a.pause();
        a.currentTime = 499;
        console.log(cs.transitionBehavior, cs.alignItems);
        a.currentTime = 500;
        console.log(cs.alignItems);
        a.finish();
        t.style.transitionBehavior = 'normal';
        t.style.alignItems = 'end';
        console.log(cs.alignItems, t.getAnimations().filter(x=>x.playState==='running').length);
        </script>"#);
    assert_eq!(logs(&mut p), ["safe center", "allow-discrete safe center", "last baseline", "end 0"]);
}

#[test]
fn discrete_anchor_effects_update_the_selected_box_and_its_position() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<!doctype html>
        <style>body{margin:0}.box{width:20px;height:10px}#a{anchor-name:--a}#b{anchor-name:--b;margin-left:80px}#t{position:absolute;position-area:bottom right;position-anchor:--a;width:10px;height:10px}</style>
        <div class=box id=a></div><div class=box id=b></div><div id=t></div><script>
        const cs=getComputedStyle(t);
        console.log(cs.positionAnchor,t.offsetLeft);
        t.style.transition='position-anchor 1s linear allow-discrete';
        t.style.positionAnchor='--b';
        const transition=t.getAnimations()[0];
        transition.pause();
        for (const ms of [499,500]) {
            transition.currentTime=ms;
            console.log(cs.positionAnchor,t.offsetLeft);
        }
        </script>"#);
    assert_eq!(logs(&mut page), ["--a 20","--a 20","--b 100"]);
}

#[test]
fn grid_track_effects_reach_layout_and_preserve_repeat_structure() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<!doctype html>
        <style>#grid {display:grid; width:200px} #sample {grid-template-rows: 4px 2fr}</style>
        <div id=grid><i id=first></i></div><div id=sample></div>
        <script>
        let move = grid.animate({gridTemplateColumns:['20px 1fr','100px 2fr']}, 1000);
        move.pause(); move.currentTime = 250;
        console.log(first.offsetWidth);
        let add = sample.animate({gridTemplateRows:['4px 2fr','12px 4fr']},
                                 {duration:1000, composite:'add'});
        add.pause(); add.currentTime = 500;
        console.log(getComputedStyle(sample).gridTemplateRows);
        const run = (from, to) => sample.animate({gridTemplateColumns:[from, to]}, 1000);
        let rep = run('repeat(2, [start] 10px auto)', 'repeat(2, [end] 30px 2fr)');
        rep.pause(); rep.currentTime = 750;
        console.log(getComputedStyle(sample).gridTemplateColumns);
        rep.cancel();
        let mismatch = run('repeat(3, 10px)', 'repeat(2, 40px)');
        mismatch.pause(); mismatch.currentTime = 250;
        console.log(getComputedStyle(sample).gridTemplateColumns);
        </script>"#);
    assert_eq!(logs(&mut page), ["40", "12px 5fr", "repeat(2, [end] 25px 2fr)", "repeat(3, 10px)"]);
}

#[test]
fn auto_repeated_grid_lists_switch_as_a_whole() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<!doctype html><div id=sample></div><script>
        const effect = sample.animate({gridTemplateColumns:[
            '10px repeat(auto-fill, 20px)', '40px repeat(auto-fill, 60px)']}, 1000);
        effect.pause(); effect.currentTime = 250;
        console.log(getComputedStyle(sample).gridTemplateColumns);
        effect.currentTime = 750;
        console.log(getComputedStyle(sample).gridTemplateColumns);
        </script>"#);
    assert_eq!(logs(&mut page), ["10px repeat(auto-fill, 20px)", "40px repeat(auto-fill, 60px)"]);
}

#[test]
fn css_keyframe_composition_uses_the_underlying_value_at_each_endpoint() {
    let mut e = engine();
    let mut page = load(&mut e, r#"<!doctype html><style>
        @keyframes wider {from {width:10px} to {width:30px; animation-composition:replace}}
        @keyframes extra {from {width:2px} to {width:6px}}
        #box {width:50px; animation: wider 1s linear both, extra 1s linear both; animation-composition:add}
        </style><div id=box></div><script>
        const effects = box.getAnimations();
        for (const a of effects) { a.pause(); a.currentTime = 500; }
        console.log(getComputedStyle(box).animationComposition, box.offsetWidth);
        </script>"#);
    assert_eq!(logs(&mut page), ["add 49"]);
}

#[test]
fn transitions_start_when_a_stylesheet_change_restyles_everything() {
    // The element gains its transition and its new value in the same
    // restyle, which a new style sheet turns into a full recomputation.
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{BOX}<script>
            const t = document.getElementById('t');
            getComputedStyle(t).width;
            t.style.transition = 'all 100s -50s linear';
            t.style.width = '200px';
            const s = document.createElement('style');
            s.textContent = '#unused {{ color: red }}';
            document.body.append(s);
            console.log(getComputedStyle(t).width, document.getAnimations().length);
            </script>"
        ),
    );
    assert_eq!(logs(&mut p), vec!["150px 1"]);
}

const SCROLLER: &str = "<!doctype html><style>body { margin: 0 } #s { width: 100px; height: 100px; overflow: hidden } #c { width: 500px; height: 500px } #t { width: 20px; height: 20px; background: green }</style><div id=s><div id=c><div style='height:200px'></div><div id=t></div></div></div>";

fn run_until(e: &mut Engine, p: &mut Page, lines: usize) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut out = Vec::new();
    while std::time::Instant::now() < deadline && out.len() < lines {
        e.tick(p);
        out.extend(logs(p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    out
}

#[test]
fn a_scroll_timeline_drives_a_script_animation_in_percentages() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{SCROLLER}<script>
            const s = document.getElementById('s'), t = document.getElementById('t');
            const tl = new ScrollTimeline({{ source: s }});
            console.log(tl.duration.toString(), tl.currentTime.toString(), tl.axis, tl.source === s);
            const a = new Animation(new KeyframeEffect(t, {{ opacity: [1, 0] }}, 1000), tl);
            a.play();
            console.log(a.playState, a.pending, a.currentTime, a.startTime);
            a.ready.then(() => {{
              console.log('ready', a.startTime.toString(), a.currentTime.toString());
              s.scrollTop = 200;
              requestAnimationFrame(() => requestAnimationFrame(() => {{
                console.log('scrolled', a.currentTime.toString(), a.effect.getComputedTiming().progress, getComputedStyle(t).opacity,
                  a.effect.getComputedTiming().duration.toString());
                let msg = '';
                try {{ a.currentTime = 10; }} catch (err) {{ msg = err.name; }}
                console.log('plain', msg);
              }}));
            }});
            </script>"
        ),
    );
    let out = run_until(&mut e, &mut p, 5);
    assert_eq!(
        out,
        vec![
            "100% 0% block true",
            "running true null null",
            "ready 0% 0%",
            "scrolled 50% 0.5 0.5 100%",
            "plain TypeError"
        ]
    );
}

#[test]
fn a_view_timeline_resolves_range_names_offsets_and_timeline_keyframe_offsets() {
    let mut e = engine();
    let mut p = load(
        &mut e,
        &format!(
            "{SCROLLER}<script>
            const s = document.getElementById('s'), t = document.getElementById('t');
            const tl = new ViewTimeline({{ subject: t }});
            // cover = [100, 220], contain = [120, 200] (scroll offsets)
            console.log(tl.source === s, tl.startOffset.toString(), tl.endOffset.toString());
            s.scrollTop = 160;
            console.log(tl.currentTime.toString(), tl.getCurrentTime('contain').toString(), tl.getCurrentTime('nonsense'));
            const a = t.animate([{{ offset: 'cover 0%', opacity: 0 }}, {{ offset: 'cover 100%', opacity: 1 }}],
              {{ timeline: tl, rangeStart: 'contain 0%', rangeEnd: {{ rangeName: 'contain', offset: CSS.percent(100) }}, fill: 'both' }});
            console.log(a.rangeStart.rangeName, a.rangeEnd.offset.toString(),
              a.effect.getKeyframes().map(k => k.computedOffset.toFixed(3)).join(','));
            const bad = [() => t.animate({{ opacity: 1 }}, {{ rangeEnd: 'contain 10em' }}),
                         () => t.animate({{ opacity: 1 }}, {{ rangeStart: 'none 10px' }}),
                         () => t.animate([{{ offset: {{ rangeName: 'entry', offset: CSS.px(0) }} }}], {{ timeline: tl }}),
                         () => new ViewTimeline({{ subject: t, inset: [] }})];
            console.log(bad.map(f => {{ try {{ f(); return 'ok'; }} catch (err) {{ return err.name; }} }}).join(','));
            a.ready.then(() => requestAnimationFrame(() => requestAnimationFrame(() =>
              console.log('progress', a.effect.getComputedTiming().progress.toFixed(3), Number(getComputedStyle(t).opacity).toFixed(3)))));
            </script>"
        ),
    );
    let out = run_until(&mut e, &mut p, 5);
    assert_eq!(
        out,
        vec![
            "true 100px 220px",
            "50% 50% null",
            "contain 100% -0.250,1.250",
            "TypeError,TypeError,TypeError,TypeError",
            "progress 0.500 0.500"
        ]
    );
}

#[test]
fn script_effects_composite_unclamped_values_and_accumulate_matrices() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <div id=a></div><div id=b></div><div id=c></div><script>
        // Keyframes are not clamped before the next effect composites them.
        const a = document.getElementById('a');
        a.animate({ opacity: [-1, -1] }, { duration: 1000, fill: 'both' });
        a.animate({ opacity: [1, 1], composite: 'add' }, { duration: 1000, fill: 'both' });
        console.log('opacity', getComputedStyle(a).opacity);
        // Matrices accumulate by decomposition: translations add, angles add.
        const b = document.getElementById('b');
        b.style.transform = 'rotate(90deg)';
        b.animate({ transform: ['translateX(100px)', 'translateX(100px)'] }, { duration: 1000, fill: 'both', composite: 'accumulate' });
        console.log('matrix', getComputedStyle(b).transform.match(/-?[\d.e-]+/g).slice(-6).map(Number).map(v => Math.round(v * 100) / 100).join(','));
        // Step easings use the left limit at a jump when reversed past the end.
        const c = document.getElementById('c');
        const anim = c.animate([{ easing: 'steps(1, start)', opacity: 0 }, { opacity: 1 }], { direction: 'reverse', duration: 1000, fill: 'both' });
        anim.currentTime = 1001;
        console.log('step', getComputedStyle(c).opacity);
        // Replacement sees through shorthands.
        const d = document.createElement('div');
        document.body.appendChild(d);
        const x = d.animate({ margin: '10px' }, { duration: 1, fill: 'forwards' });
        const y = d.animate({ marginLeft: '1px', marginTop: '2px', marginRight: '3px', marginBottom: '4px' }, { duration: 1, fill: 'forwards' });
        x.finished.then(() => requestAnimationFrame(() => console.log('replace', x.replaceState, y.replaceState)));
        // A persisted animation composes again, before the later ones.
        const e = document.createElement('div');
        document.body.appendChild(e);
        const p1 = e.animate({ opacity: 0.2 }, { duration: 1, fill: 'forwards' });
        const p2 = e.animate({ opacity: 0.3, composite: 'add' }, { duration: 1, fill: 'forwards' });
        p1.finished.then(() => requestAnimationFrame(() => { p1.persist(); console.log('persist', getComputedStyle(e).opacity); }));
        </script>"#);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut out = logs(&mut p);
    while std::time::Instant::now() < deadline && out.len() < 5 {
        e.tick(&mut p);
        out.extend(logs(&mut p));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    out.sort();
    assert_eq!(out, ["matrix 0,1,-1,0,100,0", "opacity 0", "persist 0.5", "replace removed active", "step 0"]);
}

fn settle_ticks(e: &mut Engine, p: &mut Page, n: usize) {
    for _ in 0..n {
        e.tick(p);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_scroll_timeline_script_animation_lets_the_page_idle_and_follows_scrolling() {
    let mut e = engine();
    // (No request for the page's icon: the page looks for its answer every
    // 25 ms, and this test wants no frame due.)
    e.loader.load_images = false;
    let mut p = load(
        &mut e,
        &format!(
            "{SCROLLER}<script>
            const s = document.getElementById('s'), t = document.getElementById('t');
            const tl = new ScrollTimeline({{ source: s }});
            const a = t.animate({{ opacity: [1, 0] }}, {{ timeline: tl, fill: 'both' }});
            </script>"
        ),
    );
    // Let the animation start (its ready promise, auto-aligned start time).
    settle_ticks(&mut e, &mut p, 10);
    assert_eq!(e.eval_in_page(&mut p, "getComputedStyle(t).opacity + ' ' + a.playState"), "'1 running'");
    let _ = logs(&mut p);
    // Nothing scrolls, nothing changes: no frames are asked for.
    settle_ticks(&mut e, &mut p, 5);
    assert_eq!(p.next_script_due(), None, "an idle scroll-driven animation requests no frames");
    // A scroll the engine makes itself (no script, no scroll event).
    let node = p.doc.element_by_id("s").unwrap();
    assert!(e.set_element_scroll(&mut p, node, 0.0, 200.0));
    assert!(p.next_script_due().is_some(), "a scroll of the source makes a frame due");
    settle_ticks(&mut e, &mut p, 5);
    assert_eq!(e.eval_in_page(&mut p, "getComputedStyle(t).opacity"), "'0.5'");
    settle_ticks(&mut e, &mut p, 5);
    assert_eq!(p.next_script_due(), None, "idle again after following the scroll");
    // A script scroll is followed too.
    e.eval_in_page(&mut p, "s.scrollTop = 400");
    settle_ticks(&mut e, &mut p, 5);
    assert_eq!(e.eval_in_page(&mut p, "getComputedStyle(t).opacity"), "'0'");
    settle_ticks(&mut e, &mut p, 5);
    assert_eq!(p.next_script_due(), None);
}

#[test]
fn reversed_flex_scroll_and_view_timelines_progress_from_the_scroll_origin() {
    for (style, axis, sign) in [
        ("flex-direction:row", "x", 1),
        ("flex-direction:row-reverse", "x", -1),
        ("flex-direction:row-reverse;direction:rtl", "x", 1),
        ("flex-direction:column-reverse", "y", -1),
        ("flex-direction:column-reverse;writing-mode:vertical-lr", "x", -1),
        ("flex-wrap:wrap-reverse", "y", -1),
    ] {
        let mut e = engine();
        let mut p = load(&mut e, &format!(r#"<!doctype html>
            <style>
              #s {{ display:flex;width:80px;height:80px;overflow:auto;{style} }}
              i {{ flex:none;width:{}px;height:40px }}
            </style>
            <div id=s><i></i><i></i><i id=t></i><i></i><i></i></div>"#,
            if style.starts_with("flex-wrap:") { 80 } else { 40 }));
        let got = e.eval_in_page(&mut p, &format!(r#"(() => {{
            const s=document.getElementById('s'), t=document.getElementById('t'), axis='{axis}';
            const tl=new ScrollTimeline({{source:s,axis}}), view=new ViewTimeline({{subject:t,axis}});
            return [0,60,120].map(v=>{{
                s[axis==='x'?'scrollLeft':'scrollTop']=v*{sign};
                return [tl.currentTime,view.currentTime].map(x=>x===null?'null':Math.round(x.value)).join();
            }}).join('|');
        }})()"#));
        assert_eq!(got.trim_matches(|c| c == '\'' || c == '"'), "0,0|50,50|100,100", "{style}");
    }
}

#[test]
fn script_animations_apply_to_pseudo_elements() {
    // Element.animate({ pseudoElement }) animates the pseudo-element; only the
    // properties that apply to ::marker take effect.
    let mut e = engine();
    let mut p = load(
        &mut e,
        "<!doctype html><style>#b::before { content: ''; display: inline-block; width: 4px; height: 4px }</style>
         <ul><li id=m>x</li></ul><div id=b></div><script>
         const m = document.getElementById('m'), b = document.getElementById('b');
         const cm = getComputedStyle(m, '::marker'), cb = getComputedStyle(b, '::before');
         const o = (pseudo) => ({ pseudoElement: pseudo, duration: 2, delay: -1 });
         m.animate([{ color: 'rgb(0, 100, 200)', opacity: .2 }, { color: 'rgb(200, 0, 100)', opacity: .8 }], o('::marker'));
         b.animate([{ opacity: .2 }, { opacity: .8 }], o('::before'));
         console.log([cm.color, cm.opacity, cb.opacity, getComputedStyle(m).color].join('|'));
         </script>",
    );
    assert_eq!(logs(&mut p), vec!["rgb(100, 50, 150)|1|0.5|rgb(0, 0, 0)"]);
}

#[test]
fn get_animations_exposes_pseudo_element_animations_in_composite_order() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
            @keyframes a { from { margin-left: 1px } to { margin-left: 2px } }
            #p, #p::before, #p::after, #p::marker, #c { animation: a 100s }
            #p { display: list-item }
            #p::before, #p::after { content: "x" }
        </style>
        <div id=p><div id=c></div></div>
        <script>
            const p = document.getElementById('p'), seen = [];
            p.onanimationstart = (e) => seen.push(e.target.id + e.pseudoElement);
            const name = (a) => a.effect.target.id + (a.effect.pseudoElement || '');
            console.log(document.getAnimations().map(name).join(' '));
            console.log(p.getAnimations().map(name).join(' '));
            console.log(p.getAnimations({ subtree: true }).length);
            requestAnimationFrame(() => requestAnimationFrame(() => console.log(seen.join(' '))));
        </script>"#);
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(100));
    let all = "p p::marker p::before p::after c";
    assert_eq!(logs(&mut p), [all, "p", "5", all]);
}

#[test]
fn a_css_animation_dropped_by_style_is_ordered_by_when_it_is_played_again() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>@keyframes a { to { margin-left: 2px } } @keyframes b { to { margin-top: 2px } }</style>
        <div id=t style="animation: a 100s, b 100s; width: 10px"></div>
        <script>
            const t = document.getElementById('t');
            const [a, b] = document.getAnimations();
            t.style.animation = '';
            console.log(document.getAnimations().length);
            b.play();
            a.play();
            console.log(document.getAnimations().map((x) => x.animationName).join(' '));
        </script>"#);
    assert_eq!(logs(&mut p), ["0", "b a"]);
}

#[test]
fn get_animations_sees_a_rule_inserted_through_the_cssom() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>@keyframes a {} div::after { content: '' }</style>
        <script>
            const s = document.createElement('style');
            document.head.appendChild(s);
            s.sheet.insertRule('#t::after { animation: a 100s }', 0);
            const t = document.body.appendChild(document.createElement('div'));
            t.id = 't';
            console.log(document.getAnimations().map((x) => x.effect.pseudoElement).join());
        </script>"#);
    assert_eq!(logs(&mut p), ["::after"]);
}

#[test]
fn search_text_is_a_highlight_and_highlight_styles_do_not_see_history() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
            #wrap { color: lime }
            #wrap::selection, #wrap::search-text { color: cyan; background-color: blue }
            #t::selection, #t::search-text { color: currentcolor; background-color: currentcolor }
            a::selection { color: lime } a:visited::selection { color: yellow }
        </style>
        <div id=wrap><span id=t>x</span></div><a id=a href="">y</a>
        <script>
            const s = (id, p) => getComputedStyle(document.getElementById(id), p);
            console.log(['::search-text', '::search-text:current', '.a::search-text:not(:current)', '::search-text:hover', '::search-text:past', '::search-text.a']
                .map((x) => CSS.supports('selector(' + x + ')')).join(' '));
            for (const p of ['::selection', '::search-text']) console.log(s('t', p).color, s('t', p).backgroundColor);
            console.log(s('a', '::selection').color);
        </script>"#);
    assert_eq!(logs(&mut p), ["true true true false false false", "rgb(0, 255, 0) rgb(0, 255, 0)", "rgb(0, 255, 0) rgb(0, 255, 0)", "rgb(0, 255, 0)"]);
}

#[test]
fn marker_takes_its_user_agent_defaults_and_is_hit_as_its_list_item() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
            body { margin: 0 } ol { margin: 0; padding-left: 100px }
            li { text-transform: lowercase; text-indent: 1px; line-height: 40px; font-size: 20px; list-style-type: "XX" }
        </style>
        <ol><li id=t>item</li></ol>
        <script>
            const t = document.getElementById('t'), m = getComputedStyle(t, '::marker');
            console.log(m.textTransform, m.textIndent, m.display);
            const r = t.getBoundingClientRect();
            console.log(document.elementFromPoint(r.left - 10, r.top + 20).id);
        </script>"#);
    assert_eq!(logs(&mut p), ["none 0px inline-block", "t"]);
}

#[test]
fn keyframe_values_follow_the_styles_and_registrations_they_depend_on() {
    // CSS Animations 1 §3 and Properties and Values 1 §2.4: `currentcolor`
    // and `inherit` in a keyframe are computed from the current styles, and
    // `inherit`/`initial` of a registered property from its registration.
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>
            @property --c { syntax: "<color>"; inherits: false; initial-value: black }
            @property --l { syntax: "<length>"; inherits: false; initial-value: 0px }
            @keyframes color { from { --c: currentcolor } to { --c: rgb(200, 200, 200) } }
            @keyframes length { from { --l: inherit } to { --l: 300px } }
            #outer { color: rgb(100, 100, 100); --l: 100px }
            #c { animation: color 100s -50s linear paused }
            #l { animation: length 100s -50s linear paused }
        </style>
        <div id=outer><div id=c></div><div id=l></div></div>
        <script>
            const read = () => console.log(getComputedStyle(c).getPropertyValue('--c'), getComputedStyle(l).getPropertyValue('--l'));
            read();
            outer.style.color = 'rgb(50, 50, 50)';
            outer.style.setProperty('--l', '200px');
            read();
        </script>"#);
    assert_eq!(logs(&mut p), ["rgb(150, 150, 150) 200px", "rgb(125, 125, 125) 250px"]);
}

#[test]
fn removing_an_element_cancels_its_animation_and_transition() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>@keyframes a { to { margin-left: 100px } } #a { animation: a 100s paused } #t { transition: margin-left 100s }</style>
        <div id=a></div><div id=t></div>
        <script>
            a.onanimationcancel = () => console.log('animationcancel');
            t.ontransitioncancel = () => console.log('transitioncancel');
            setTimeout(() => { getComputedStyle(t).marginLeft; t.style.marginLeft = '10px'; getComputedStyle(t).marginLeft; }, 0);
            setTimeout(() => { a.remove(); t.remove(); }, 20);
        </script>"#);
    e.settle_for_snapshot(&mut p, std::time::Duration::from_millis(200));
    let mut seen = logs(&mut p);
    seen.sort();
    assert_eq!(seen, ["animationcancel", "transitioncancel"]);
}

#[test]
fn revert_layer_in_a_keyframe_keeps_the_underlying_value() {
    let mut e = engine();
    let mut p = load(&mut e, r#"<!doctype html>
        <style>@keyframes r { from, to { width: revert-layer } } img { animation: r 2s -1s paused }</style>
        <img width=44 height=33>
        <script>console.log(getComputedStyle(document.querySelector('img')).width)</script>"#);
    assert_eq!(logs(&mut p), ["44px"]);
}
