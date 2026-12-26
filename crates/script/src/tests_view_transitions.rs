//! The view transition state machine (`js/view_transitions.js`) against the
//! mock environment, whose hooks have no rendering: capture succeeds, the
//! pseudo-element animations end at once.

use crate::tests::{run, setup};
use crate::*;

fn pump(env: &mut crate::tests::MockEnv, host: &mut ScriptHost, from: u32, to: u32) -> Vec<String> {
    let before = env.logs.len();
    let mut t = from;
    while t <= to {
        host.run_timers(env, t as f64);
        host.run_jobs(env);
        t += 20;
    }
    env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()).collect()
}

#[test]
fn checking_for_a_transition_needs_no_frame_hook() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const start = document.startViewTransition;
        console.log(typeof start, document.activeViewTransition, document.body.activeViewTransition);
        console.log(typeof Object.getOwnPropertyDescriptor(window, 'ViewTransition').get);
    "#);
    assert_eq!(out, ["function null null", "function"]);
    assert!(host.state.borrow().vt_hook.is_none());
    let mut out = run(&mut env, &mut host, r#"
        delete window.ViewTransitionTypeSet;
        const t = document.documentElement.startViewTransition();
        console.log(t instanceof ViewTransition, t === document.activeViewTransition,
                    t === document.documentElement.activeViewTransition, 'ViewTransitionTypeSet' in window);
        t.finished.then(() => console.log(document.activeViewTransition));
    "#);
    assert!(host.state.borrow().vt_hook.is_some());
    out.extend(pump(&mut env, &mut host, 1000, 1600));
    assert_eq!(out, ["true true true false", "null"]);
}

#[test]
fn promises_resolve_in_order_and_the_transition_ends() {
    let (mut env, mut host) = setup("<body><div id=a>x</div></body>");
    let mut out = run(&mut env, &mut host, r#"
        const log = (s) => console.log(s);
        const t = document.startViewTransition(() => { log('callback'); });
        log(document.activeViewTransition === t);
        t.updateCallbackDone.then(() => log('updateCallbackDone'));
        t.ready.then(() => log('ready'));
        t.finished.then(() => log('finished'));
        log(t.types instanceof ViewTransitionTypeSet);
        log(Object.prototype.toString.call(t));
    "#);
    out.extend(pump(&mut env, &mut host, 1000, 1600));
    out.extend(run(&mut env, &mut host, "console.log(document.activeViewTransition)"));
    assert_eq!(out, ["true", "true", "[object ViewTransition]", "callback", "updateCallbackDone", "ready", "finished", "null"]);
}

#[test]
fn a_new_transition_skips_the_active_one() {
    let (mut env, mut host) = setup("<body></body>");
    let mut out = run(&mut env, &mut host, r#"
        const a = document.startViewTransition(() => console.log('cb a'));
        a.ready.catch((e) => console.log('a ready ' + e.name));
        a.finished.then(() => console.log('a finished'));
        const b = document.startViewTransition(() => console.log('cb b'));
        b.finished.then(() => console.log('b finished'));
        console.log(document.activeViewTransition === b);
    "#);
    out.extend(pump(&mut env, &mut host, 1000, 1600));
    assert_eq!(out, ["true", "a ready AbortError", "cb a", "a finished", "cb b", "b finished"]);
}

#[test]
fn callback_errors_reject_every_promise() {
    let (mut env, mut host) = setup("<body></body>");
    let mut out = run(&mut env, &mut host, r#"
        const t = document.startViewTransition(() => Promise.reject('boom'));
        for (const k of ['updateCallbackDone', 'ready', 'finished']) t[k].catch((e) => console.log(k + ' ' + e));
    "#);
    out.extend(pump(&mut env, &mut host, 1000, 1600));
    assert_eq!(out, ["updateCallbackDone boom", "ready boom", "finished boom"]);
}

#[test]
fn skip_transition_rejects_ready_but_still_runs_the_callback() {
    let (mut env, mut host) = setup("<body></body>");
    let mut out = run(&mut env, &mut host, r#"
        const t = document.startViewTransition(() => console.log('callback'));
        t.skipTransition();
        console.log(document.activeViewTransition);
        t.ready.catch((e) => console.log('ready ' + e.name + ' ' + e.code));
        t.finished.then(() => console.log('finished'));
    "#);
    out.extend(pump(&mut env, &mut host, 1000, 1600));
    assert_eq!(out, ["null", "ready AbortError 20", "callback", "finished"]);
}

#[test]
fn a_callback_that_never_settles_times_out() {
    let (mut env, mut host) = setup("<body></body>");
    let mut out = run(&mut env, &mut host, r#"
        const t = document.startViewTransition(() => new Promise(() => {}));
        t.ready.catch((e) => console.log('ready ' + e.name));
        t.updateCallbackDone.then(() => console.log('unexpected'));
        t.finished.then(() => console.log('unexpected'));
    "#);
    out.extend(pump(&mut env, &mut host, 1000, 4000));
    assert!(out.is_empty(), "{out:?}");
    out.extend(pump(&mut env, &mut host, 4020, 6000));
    assert_eq!(out, ["ready TimeoutError"]);
}

#[test]
fn options_dictionary_sets_types_and_update() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const t = document.startViewTransition({ update() {}, types: ['a', 'b', 'a'] });
        console.log([...t.types].join());
        t.types.add('c');
        console.log(t.types.has('c'), t.types.size, t.types === t.types);
        for (const bad of [1, 'x', true]) { try { document.startViewTransition(bad); console.log('no throw'); } catch (e) { console.log(e.name); } }
        try { document.startViewTransition({ update: 3 }); } catch (e) { console.log(e.name); }
        try { new ViewTransition(); } catch (e) { console.log(e.name); }
    "#);
    assert_eq!(out, ["a,b", "true 3 true", "TypeError", "TypeError", "TypeError", "TypeError", "TypeError"]);
}

#[test]
fn view_transition_rule_parses_descriptors() {
    let (mut env, mut host) = setup("<style>@view-transition { navigation: auto; types: a b\\ c; }</style><body></body>");
    let out = run(&mut env, &mut host, r#"
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('@view-transition { navigation: none; types: x y }');
        const r = sheet.cssRules[0];
        console.log(r instanceof CSSViewTransitionRule, r.type, r.navigation, r.types.join('|'), r.cssText);
        sheet.replaceSync('@view-transition { navigation: foo; types: abc none }');
        console.log(sheet.cssRules[0].cssText);
        sheet.replaceSync('@view-transition foo { }');
        console.log(sheet.cssRules.length);
    "#);
    assert_eq!(out, ["true 0 none x|y @view-transition { navigation: none; types: x y; }", "@view-transition { }", "0"]);
}
