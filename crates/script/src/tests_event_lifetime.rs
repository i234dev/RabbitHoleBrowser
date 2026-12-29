//! An event that a page keeps goes on answering with the target it had.
use crate::tests::{run, setup, MockEnv};
use crate::{js::{ObjectId, Value}, ScriptHost};
use std::time::{Duration, Instant};

/// What takes the places that a collection left free.
const FILLS: [(&str, &str); 4] = [
    ("nothing", ""),
    ("objects", "for (let i = 0; i < 4000; i++) filler.push({ other: i });"),
    ("arrays", "for (let i = 0; i < 4000; i++) filler.push([i]);"),
    ("functions", "for (let i = 0; i < 4000; i++) { let inner = i; filler.push(() => inner++); }"),
];

const LOOK: &str = r#"(() => {
    const what = (read) => {
        try {
            const v = read();
            if (v === null || typeof v !== 'object') return typeof v + ':' + String(v).slice(0, 30);
            if (v.mark === 'kept') return Object.prototype.toString.call(v) + ' kept';
            return Object.prototype.toString.call(v) + ' ' + String(v.mark) + ' ' + Object.getOwnPropertyNames(v).slice(0, 4).join(',');
        } catch (e) { return 'threw ' + String(e).slice(0, 120); }
    };
    console.log('seen target=' + what(() => saved.target) + ' source=' + what(() => saved.srcElement)
        + ' current=' + what(() => saved.currentTarget) + ' path=' + what(() => saved.composedPath().length));
})()"#;

fn global_object(host: &mut ScriptHost, name: &str) -> ObjectId {
    let realm = host.realm();
    let global = realm.global();
    realm.get_str(Value::Object(global), name).unwrap().as_object().unwrap()
}

/// Run what is due until the page has saved an event.
fn until_saved(env: &mut MockEnv, host: &mut ScriptHost) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while run(env, host, "console.log(typeof saved)") != ["object"] {
        assert!(Instant::now() < deadline, "no event: {:?}", env.logs);
        env.now += 1.0;
        let now = env.now;
        host.run_timers(env, now);
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `make` lets one event of an object with `mark` 'kept' become the global
/// `saved` and keeps no other reference to the object.
fn check(tag: &str, make: &str) {
    let mut seen = Vec::new();
    for (fill, code) in FILLS {
        let (mut env, mut host) = setup("<body></body>");
        env.fetches.insert("https://example.test/plain".into(), (200, "text/plain".into(), "text".into()));
        env.fetches.insert("https://example.test/w.js".into(), (200, "text/javascript".into(), "postMessage(1)".into()));
        run(&mut env, &mut host, "var saved, filler = []; function keep(e) { saved = e; }");
        run(&mut env, &mut host, make);
        until_saved(&mut env, &mut host);
        for _ in 0..4 {
            env.now += 10.0;
            let now = env.now;
            host.run_timers(&mut env, now);
            host.gc();
        }
        let before = env.logs.len();
        let filled = host.run_script(&mut env, code, "fill.js", false);
        let looked = host.run_script(&mut env, LOOK, "look.js", false);
        let line = env.logs[before..].iter().find(|(_, l)| l.starts_with("seen ")).map(|(_, l)| l.clone());
        let want = format!("seen target=[object {tag}] kept source=[object {tag}] kept current=object:null path=number:0");
        if line.as_deref() != Some(&want) {
            seen.push(format!("{fill}: {line:?} fill={filled:?} look={looked:?} errors={:?}", env.errors()));
        }
        // The event is all that keeps it.
        let event = global_object(&mut host, "saved");
        run(&mut env, &mut host, "saved = undefined; void 0;");
        host.gc();
        host.gc();
        if host.realm().heap.try_get(event).is_some_and(|o| o.class_name().is_some_and(|c| c.ends_with("Event"))) {
            seen.push(format!("{fill}: the event itself stays"));
        }
    }
    assert!(seen.is_empty(), "{tag}\n{}", seen.join("\n"));
}

#[test]
fn event_lifetime_xhr() {
    check("XMLHttpRequest", "(() => { const t = new XMLHttpRequest(); t.mark = 'kept'; t.onload = keep; t.open('GET', '/plain'); t.send(); })()");
}

#[test]
fn event_lifetime_event_target() {
    check("EventTarget", "(() => { const t = new EventTarget(); t.mark = 'kept'; t.addEventListener('x', keep); t.dispatchEvent(new Event('x')); })()");
}

#[test]
fn event_lifetime_abort_signal() {
    check("AbortSignal", "(() => { const c = new AbortController(); c.signal.mark = 'kept'; c.signal.onabort = keep; c.abort(); })()");
}

#[test]
fn event_lifetime_message_port() {
    check("MessagePort", "(() => { const c = new MessageChannel(), t = c.port2; t.mark = 'kept'; t.onmessage = (e) => { keep(e); e.target.close(); }; c.port1.postMessage(1); })()");
}

#[test]
fn event_lifetime_worker() {
    check("Worker", "(() => { const t = new Worker('/w.js'); t.mark = 'kept'; t.onmessage = (e) => { keep(e); e.target.terminate(); }; })()");
}

/// Collections in the middle of marking, and new targets for old events.
#[test]
fn event_lifetime_many_short_lived_targets() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        const kept = [];
        const send = (e, n) => { const t = new EventTarget(); t.n = n; t.dispatchEvent(e); return e; };
        let wrong = 0;
        for (let i = 0; i < 1500; i++) {
            kept.push(send(new Event('x'), i));
            if (i >= 40) send(kept[i - 40], i - 40);
            for (let k = 0; k < 20; k++) ({ other: k });
        }
        for (let i = 0; i < kept.length; i++) if (kept[i].target.n !== i) wrong++;
        console.log(wrong);
    "#);
    assert_eq!(out, ["0"]);
    host.gc();
    assert_eq!(run(&mut env, &mut host, "console.log(kept.filter((e, i) => e.target.n !== i).length)"), ["0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Collections while a listener runs, when only the event leads to its target.
#[test]
fn event_lifetime_path_while_a_listener_runs() {
    let (mut env, mut host) = setup("<body></body>");
    assert_eq!(run(&mut env, &mut host, r#"
        let wrong = 0, ran = 0;
        const look = (e) => {
            ran++;
            const junk = [];
            for (let i = 0; i < 3000; i++) junk.push({ other: i });
            const path = e.composedPath();
            if (path.length !== 1 || path[0].n !== e.n || e.currentTarget.n !== e.n || e.target.n !== e.n) wrong++;
        };
        for (let i = 0; i < 60; i++) {
            const e = new Event('x'); e.n = i;
            (() => { const t = new EventTarget(); t.n = i; t.addEventListener('x', look); return t; })().dispatchEvent(e);
            if (e.target.n !== i || e.currentTarget !== null || e.composedPath().length) wrong++;
        }
        console.log(ran, wrong);
    "#), ["60 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}
