//! An event that a page keeps goes on answering with the target it had.
use crate::tests::{run, setup, MockEnv};
use crate::{host::TargetKey, js::{ObjectId, ObjectKind, Value}, ScriptHost};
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
        if host.realm().heap.try_get_cached(event).is_some_and(|o| o.class_name().is_some_and(|c| c.ends_with("Event"))) {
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

/// Listeners of targets that are not nodes, and the values the host roots.
fn kept(host: &ScriptHost) -> (usize, usize, usize) {
    let (listeners, counts, root_array) = {
        let st = host.state.borrow();
        let object = |key: &TargetKey| matches!(key, TargetKey::Object(_));
        (st.listeners.keys().filter(|k| object(k)).count(), st.listener_counts.keys().filter(|k| object(&k.0)).count(), st.root_array)
    };
    let realm = host.agent.realm_mut();
    let ObjectKind::Array { elements, .. } = &realm.obj(root_array).kind else { panic!("root array") };
    (listeners, counts, elements.len())
}

/// A listener belongs to the object it was added to, not to its number.
#[test]
fn event_lifetime_listeners_end_with_their_target() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, "var calls = 0, made = [];");
    host.gc();
    host.gc();
    let before = kept(&host);
    run(&mut env, &mut host, r#"
        (() => { for (let i = 0; i < 500; i++) {
            const t = new EventTarget(), f = () => { calls++; };
            t.addEventListener('x', f); t.addEventListener('y', f); t.addEventListener('x', f, true);
            new AbortController().signal.onabort = f;
        } })();
    "#);
    host.gc();
    host.gc();
    assert_eq!(kept(&host), before);
    assert_eq!(run(&mut env, &mut host, r#"
        for (let i = 0; i < 4000; i++) { const t = new EventTarget(); made.push(t); t.dispatchEvent(new Event('x')); }
        console.log(calls);
    "#), ["0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// The same while the collector works in slices, with targets that stay.
#[test]
fn event_lifetime_listeners_of_many_targets() {
    let (mut env, mut host) = setup("<body></body>");
    assert_eq!(run(&mut env, &mut host, r#"
        let wrong = 0, calls = 0;
        const stay = [];
        const make = (i) => { const t = new EventTarget(); t.n = i; t.addEventListener('x', (e) => { calls++; if (e.target.n !== i) wrong++; }); return t; };
        for (let i = 0; i < 100; i++) stay.push(make(i));
        for (let round = 0; round < 40; round++) {
            for (let i = 0; i < 200; i++) {
                make(1000 + i);
                new EventTarget().dispatchEvent(new Event('x'));
            }
            for (const t of stay) t.dispatchEvent(new Event('x'));
        }
        console.log(calls, wrong);
    "#), ["4000 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// While the host cannot forget a dead object, no other gets its number.
#[test]
fn event_lifetime_numbers_wait_for_the_host() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, "var targets = []; (() => { for (let i = 0; i < 50; i++) { targets.push(new EventTarget()); targets[i].addEventListener('x', () => {}); } })();");
    let state = host.state.clone();
    let numbers: Vec<ObjectId> = state.borrow().listeners.keys().filter_map(|k| match k { TargetKey::Object(o) => Some(*o), _ => None }).collect();
    assert_eq!(numbers.len(), 50);
    let realm = host.agent.realm_mut();
    let busy = state.borrow();
    realm.define_global("targets", Value::Undefined);
    realm.gc();
    realm.gc();
    let dead: Vec<ObjectId> = numbers.into_iter().filter(|&o| realm.heap.try_get_cached(o).is_none()).collect();
    assert!(dead.len() >= 49, "{}", dead.len());
    realm.heap.trim_slots();
    let made: Vec<_> = (0..20_000).map(|_| realm.new_object()).collect();
    assert!(!made.iter().any(|o| dead.contains(o)));
    drop(busy);
    realm.gc();
    assert!(!dead.iter().any(|&o| state.borrow().listeners.contains_key(&TargetKey::Object(o))));
    let made: Vec<_> = (0..20_000).map(|_| realm.new_object()).collect();
    assert!(made.iter().any(|o| dead.contains(o)));
}

/// A node of a frame that is gone, known only to an observer and to an ARIA
/// reference of the page.
#[test]
fn event_lifetime_nodes_of_a_gone_realm() {
    let (mut env, mut host) = setup("<body><p id=p></p></body>");
    let mut frame_env = MockEnv::new("<body></body>");
    let mut frame = ScriptHost::new_in_agent(&mut frame_env, &host.agent());
    let element = frame.enter(&mut frame_env, |realm| realm.eval("document.implementation.createHTMLDocument('x').body", "f.js").map_err(|e| realm.error_to_string(&e))).unwrap();
    let id = element.as_object().unwrap();
    host.enter(&mut env, |realm| {
        let global = realm.global();
        realm.define_global("other", element.clone());
        assert!(realm.obj(global).props.get(&"other".into()).is_some());
        Ok(())
    }).unwrap();
    drop(element);
    run(&mut env, &mut host, "var made = [], watch = new MutationObserver(() => {}); watch.observe(other, { childList: true }); p.ariaActiveDescendantElement = other; other = null;");
    drop(frame);
    for _ in 0..4 {
        run(&mut env, &mut host, "void 0");
        host.gc();
    }
    assert!(host.realm().heap.try_get_cached(id).is_none(), "the node stays: nothing is tested");
    assert_eq!(run(&mut env, &mut host, r#"
        console.log(p.ariaActiveDescendantElement);
        for (let i = 0; i < 6000; i++) made.push(document.createElement('b'));
        console.log(p.ariaActiveDescendantElement);
        watch.disconnect();
        watch.observe(p, { childList: true });
        watch.disconnect();
    "#), ["null", "null"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// What a promise waits for runs in the task it was asked from, which only
/// the reaction may still name.
#[test]
fn event_lifetime_task_of_a_pending_reaction() {
    for (fill, code) in FILLS {
        let (mut env, mut host) = setup("<body></body>");
        run(&mut env, &mut host, r#"
            var filler = [], open, order = [];
            (() => {
                const gate = new Promise((r) => { open = r; });
                scheduler.postTask(() => { gate.then(() => scheduler.yield()).then(() => { order.push('low'); }); }, { priority: 'background' });
            })();
        "#);
        for _ in 0..6 {
            env.now += 10.0;
            let now = env.now;
            host.run_timers(&mut env, now);
            host.gc();
        }
        run(&mut env, &mut host, code);
        run(&mut env, &mut host, "open(); void 0;");
        run(&mut env, &mut host, "scheduler.postTask(() => { order.push('high'); }, { priority: 'user-blocking' }); void 0;");
        for _ in 0..6 {
            env.now += 10.0;
            let now = env.now;
            host.run_timers(&mut env, now);
        }
        assert_eq!(run(&mut env, &mut host, "console.log(order.join())"), ["high,low"], "{fill}: {:?}", env.errors());
        assert!(env.errors().is_empty(), "{fill}: {:?}", env.errors());
    }
}

/// The prototypes that natives give to what a module exports stay without
/// the constructors, which a page can delete.
#[test]
fn event_lifetime_prototypes_of_exports() {
    for (fill, code) in FILLS {
        let (mut env, mut host) = setup("<body></body>");
        run(&mut env, &mut host, r#"
            var filler = [], module = new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 5,3,1,0,1, 7,5,1,1,109,2,0]));
            delete WebAssembly.Memory;
        "#);
        host.gc();
        host.gc();
        run(&mut env, &mut host, code);
        assert_eq!(run(&mut env, &mut host, r#"
            const memory = new WebAssembly.Instance(module).exports.m, proto = Object.getPrototypeOf(memory);
            console.log(Object.prototype.toString.call(memory), typeof proto.grow, filler.includes(proto));
        "#), ["[object WebAssembly.Memory] function false"], "{fill}");
    }
}

/// A walker keeps its filter, and the filter goes with the walker.
#[test]
fn event_lifetime_filter_of_a_walker() {
    for make in ["createTreeWalker", "createNodeIterator"] {
        let (mut env, mut host) = setup("<body><p><i></i></p></body>");
        run(&mut env, &mut host, &format!(r#"
            var made = [], walker = (() => {{
                const filter = {{ acceptNode: (n) => n.localName === 'i' ? 1 : 3 }};
                globalThis.saved = filter;
                return document.{make}(document.body, 1, filter);
            }})();
            delete walker.filter;
        "#));
        let filter = global_object(&mut host, "saved");
        run(&mut env, &mut host, "saved = null;");
        host.gc();
        host.gc();
        assert!(host.realm().heap.try_get(filter).is_some());
        assert_eq!(run(&mut env, &mut host, r#"
            for (let i = 0; i < 4000; i++) made.push({ acceptNode: () => 2 });
            console.log(walker.nextNode().localName, walker.nextNode());
            made = null;
        "#), ["i null"], "{make}");
        run(&mut env, &mut host, "walker = null; void 0;");
        host.gc();
        host.gc();
        assert!(host.realm().heap.try_get_cached(filter).is_none(), "{make}: the filter stays");
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }
}

/// The tasks that the host remembers by the number of a wrapper.
#[test]
fn event_lifetime_tasks_by_number() {
    let (mut env, mut host) = setup("<body></body>");
    host.enter(&mut env, |realm| {
        let id = realm.new_object();
        realm.set_host_keyed(id);
        let state = crate::host::state();
        let mut st = state.borrow_mut();
        st.element_toggle_tasks.insert(id, (1, "closed"));
        st.pending_selectedcontent_updates.insert(id);
        Ok(())
    }).unwrap();
    host.gc();
    host.gc();
    let st = host.state.borrow();
    assert!(st.element_toggle_tasks.is_empty() && st.pending_selectedcontent_updates.is_empty());
}

/// A listener that uses its target does not keep it.
#[test]
fn event_lifetime_listener_that_uses_its_target() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, "var other = new EventTarget(), calls = 0;");
    host.gc();
    host.gc();
    let before = kept(&host);
    let live = host.realm().heap.live_count;
    run(&mut env, &mut host, r#"
        (() => { for (let i = 0; i < 500; i++) {
            const t = new EventTarget(), f = () => t;
            t.addEventListener('x', f); t.addEventListener('y', { handleEvent: f });
        } })();
    "#);
    host.gc();
    host.gc();
    assert_eq!(kept(&host), before);
    assert!(host.realm().heap.live_count < live + 500, "{} objects, {live} before", host.realm().heap.live_count);
    // One that is reached keeps its listeners, each until it is removed.
    run(&mut env, &mut host, r#"
        (() => {
            const f = () => { calls++; }, g = () => { calls += 10; };
            other.addEventListener('x', f); other.addEventListener('x', g); other.addEventListener('x', () => { calls += 100; }, { once: true });
            globalThis.stop = () => other.removeEventListener('x', f);
        })();
    "#);
    host.gc();
    host.gc();
    assert_eq!(run(&mut env, &mut host, "other.dispatchEvent(new Event('x')); stop(); other.dispatchEvent(new Event('x')); console.log(calls, Object.getOwnPropertySymbols(other).length);"), ["121 0"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// Whoever will send an event keeps the target, also when nothing else does
/// but the listener itself.
#[test]
fn event_lifetime_targets_that_wait_for_an_event() {
    let kinds = [
        ("timeout", "const t = AbortSignal.timeout(50); t.addEventListener('abort', () => { console.log('timeout', t.aborted); });", ""),
        ("port", "const c = new MessageChannel(), t = c.port2; globalThis.port = c.port1; t.addEventListener('message', () => { console.log('port', t instanceof MessagePort); }); t.start();", "port.postMessage(1);"),
        ("channel", "const t = new BroadcastChannel('c'); t.addEventListener('message', () => { console.log('channel', t.name === 'c'); });", "new BroadcastChannel('c').postMessage(1);"),
        ("xhr", "const t = new XMLHttpRequest(); t.addEventListener('load', () => { console.log('xhr', t.responseText === 'text'); }); t.open('GET', '/plain'); t.send();", ""),
        ("reader", "const t = new FileReader(); t.addEventListener('load', () => { console.log('reader', t.result === 'a'); }); t.readAsText(new Blob(['a']));", ""),
        ("worker", "const t = new Worker('/w.js'); t.addEventListener('message', () => { console.log('worker', t instanceof Worker); t.terminate(); });", ""),
    ];
    for (name, make, after) in kinds {
        let (mut env, mut host) = setup("<body></body>");
        env.fetches.insert("https://example.test/plain".into(), (200, "text/plain".into(), "text".into()));
        env.fetches.insert("https://example.test/w.js".into(), (200, "text/javascript".into(), "postMessage(1)".into()));
        run(&mut env, &mut host, &format!("(() => {{ {make} }})();"));
        host.gc();
        host.gc();
        run(&mut env, &mut host, after);
        let deadline = Instant::now() + Duration::from_secs(10);
        while env.logs.is_empty() && Instant::now() < deadline {
            env.now += 10.0;
            let now = env.now;
            host.run_timers(&mut env, now);
            host.gc();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(env.logs.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(), [format!("{name} true")]);
    }
}

/// A target of a frame that is gone does not keep its listeners, though the page keeps the target.
#[test]
fn event_lifetime_listeners_of_a_gone_realm() {
    let (mut env, mut host) = setup("<body></body>");
    let mut frame_env = MockEnv::new("<body></body>");
    let mut frame = ScriptHost::new_in_agent(&mut frame_env, &host.agent());
    let made = frame.enter(&mut frame_env, |realm| {
        let pair = realm.eval("(() => { const t = new EventTarget(), f = () => {}; t.addEventListener('x', f); return { t, f }; })()", "f.js").map_err(|e| realm.error_to_string(&e))?;
        let pair = pair.as_object().unwrap();
        let get = |realm: &rabbithole_js::Realm, name: &str| realm.obj(pair).props.get(&name.into()).unwrap().value.clone();
        Ok([get(realm, "t"), get(realm, "f")])
    }).unwrap();
    let [target, listener] = made.map(|value| value.as_object().unwrap());
    host.enter(&mut env, |realm| { realm.define_global("target", rabbithole_js::Value::Object(target)); Ok(()) }).unwrap();
    host.gc();
    assert!(host.realm().heap.try_get(listener).is_some());
    drop(frame);
    for _ in 0..4 {
        run(&mut env, &mut host, "void 0");
        host.gc();
    }
    assert!(host.realm().heap.try_get(target).is_some());
    assert!(host.realm().heap.try_get_cached(listener).is_none(), "the target keeps what listened on it");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// The wrapper of a node keeps what listens on it and its list of children,
/// also when the node moves to another document and back.
#[test]
fn event_lifetime_wrapper_keeps_its_own() {
    let (mut env, mut host) = setup("<body><p id=p>a<b>b</b></p></body>");
    run(&mut env, &mut host, "var calls = 0;");
    let before = kept(&host).2;
    run(&mut env, &mut host, r#"
        (() => {
            const p = document.getElementById('p'), f = () => { calls++; };
            p.addEventListener('x', f);
            p.addEventListener('x', { handleEvent() { calls += 10; } });
            p.childNodes.mark = 'kept';
            globalThis.stop = () => p.removeEventListener('x', f);
        })();
    "#);
    host.gc();
    host.gc();
    assert_eq!(kept(&host).2, before, "roots of the page");
    let look = "document.getElementById('p').dispatchEvent(new Event('x')); console.log(calls, document.getElementById('p').childNodes.mark, document.getElementById('p').childNodes.length);";
    assert_eq!(run(&mut env, &mut host, look), ["11 kept 2"]);
    run(&mut env, &mut host, "document.implementation.createHTMLDocument('').body.append(document.getElementById('p')); var p = null;");
    host.gc();
    host.gc();
    assert_eq!(run(&mut env, &mut host, "console.log(document.getElementById('p'));"), ["null"]);
    run(&mut env, &mut host, "var q = document.createElement('p'); q.id = 'p'; q.addEventListener('x', () => { calls = 'q'; }); var other = document.implementation.createHTMLDocument(''); other.body.append(q); q = null;");
    host.gc();
    host.gc();
    run(&mut env, &mut host, "document.body.append(other.getElementById('p'));");
    host.gc();
    host.gc();
    assert_eq!(run(&mut env, &mut host, "document.getElementById('p').dispatchEvent(new Event('x')); stop(); console.log(calls);"), ["q"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// The wrapper keeps the function of a handler attribute until the attribute changes.
#[test]
fn event_lifetime_handler_attributes() {
    let (mut env, mut host) = setup("<body><p id=p onclick='calls++; this.own = (this.own || 0) + 1'></p></body>");
    run(&mut env, &mut host, "var calls = 0, p = document.getElementById('p');");
    let before = kept(&host).2;
    run(&mut env, &mut host, "p.click();");
    host.gc();
    host.gc();
    assert_eq!(kept(&host).2, before, "roots of the page");
    let live = host.realm().heap.live_count;
    assert_eq!(run(&mut env, &mut host, "p.click(); console.log(calls, p.own);"), ["2 2"]);
    run(&mut env, &mut host, "for (let i = 0; i < 500; i++) { p.setAttribute('onclick', 'calls += 10'); p.click(); }");
    host.gc();
    host.gc();
    assert!(host.realm().heap.live_count < live + 100, "{} objects, {live} before", host.realm().heap.live_count);
    run(&mut env, &mut host, "p.setAttribute('onclick', 'p.removeAttribute(\"onclick\"); calls = \"last\"'); p.click(); p.click();");
    assert_eq!(run(&mut env, &mut host, "console.log(calls);"), ["last"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// A signal ends listeners of targets that died and that the sweep under way
/// has taken already, or not yet.
#[test]
fn event_lifetime_abort_while_sweeping() {
    use rabbithole_js::heap::GcPhase;
    // (With RH_GC_STRESS the collections come by themselves.)
    for slices in 0..5 {
        let (mut env, mut host) = setup("<body></body>");
        run(&mut env, &mut host, r#"
            var ended = 0, control = new AbortController(), kept = new EventTarget();
            control.signal.addEventListener('abort', () => { ended++; });
            kept.addEventListener('x', () => { ended += 10; }, { signal: control.signal });
        "#);
        host.gc();
        run(&mut env, &mut host, "(() => { for (let i = 0; i < 20000; i++) new EventTarget().addEventListener('x', () => {}, { signal: control.signal }); })();");
        host.realm().heap.finish_cycle();
        host.realm().request_idle_gc();
        let mut slice = |host: &mut ScriptHost| host.realm().gc_idle(std::time::Instant::now() + std::time::Duration::from_micros(400));
        for _ in 0..100_000 {
            if host.realm().heap.phase() == GcPhase::Sweeping || !slice(&mut host) { break; }
        }
        for _ in 0..slices { slice(&mut host); }
        assert_eq!(run(&mut env, &mut host, "control.abort(); kept.dispatchEvent(new Event('x')); console.log(ended);"), ["1"], "{slices}");
        host.gc();
        host.gc();
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }
}

/// An object listener goes on being `this` of its `handleEvent`, also when only the dispatch has it.
#[test]
fn event_lifetime_of_an_object_listener() {
    let (mut env, mut host) = setup("<body></body>");
    let before = host.realm().heap.collections;
    assert_eq!(run(&mut env, &mut host, r#"
        const fill = (i) => ({ other: i }), seen = [];
        const work = () => { let kept = []; for (let i = 0; i < 150000; i++) { kept.push(fill(i)); if (kept.length > 5000) kept = []; } };
        const target = new EventTarget();
        for (let n = 0; n < 4; n++) {
            (() => {
                const listener = { n };
                Object.defineProperty(listener, 'handleEvent', { get: () => { work(); return function () { seen.push(this.n); }; } });
                target.addEventListener('x', listener, { once: true });
            })();
            target.dispatchEvent(new Event('x'));
        }
        console.log(seen.join());
    "#), ["0,1,2,3"], "{:?}", env.errors());
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

const WORK: &str = "var kept = []; function work() { for (let i = 0; i < 400000; i++) { kept.push({ other: i }); if (kept.length > 5000) kept = []; } }";

/// The error of a script stays alive while the reactions left from before run.
#[test]
fn event_lifetime_of_the_error_of_a_script() {
    let (mut env, mut host) = setup("<body><x-a id=a></x-a></body>");
    run(&mut env, &mut host, WORK);
    run(&mut env, &mut host, "customElements.define('x-a', class extends HTMLElement { connectedCallback() { if (this.ready) work(); this.ready = true; } });");
    let node = crate::host::NodeRef::main(crate::tests::find(&env, "x-a"));
    host.state.borrow_mut().shadow.ce_queue.push(crate::shadow::CeReaction::Connected(node));
    let before = host.realm().heap.collections;
    let r = host.run_script(&mut env, "throw { toString: () => 'the error' };", "throws.js", false);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert_eq!(r, Err("the error".to_string()));
}

/// The same for a module that does not compile, while jobs run.
#[test]
fn event_lifetime_of_the_error_of_a_module() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, WORK);
    host.enter(&mut env, |realm| realm.eval("Promise.resolve().then(work); 0", "job.js").map(|_| ()).map_err(|e| realm.error_to_string(&e))).unwrap();
    let before = host.realm().heap.collections;
    let r = host.run_script(&mut env, "let a; let a;", "module.js", true);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(r.as_ref().is_err_and(|e| e.contains("SyntaxError")), "{r:?}");
}

/// Runs `code` after [`WORK`]; the log, and that the collector ran and nothing was reported.
fn logs_while_collecting(html: &str, code: &str) -> Vec<String> {
    let (mut env, mut host) = setup(html);
    run(&mut env, &mut host, WORK);
    let before = host.realm().heap.collections;
    let out = run(&mut env, &mut host, code);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(env.errors().is_empty(), "{:?}", env.errors());
    out
}

/// A click that the host makes stays one while the dispatch asks for an interface object.
#[test]
fn event_lifetime_of_a_click_made_by_the_host() {
    assert_eq!(logs_while_collecting("<body><button id=b></button></body>", r#"
        const real = MouseEvent, seen = [];
        Object.defineProperty(window, 'MouseEvent', { configurable: true, get: () => { work(); return real; } });
        b.addEventListener('click', (e) => seen.push(e.type + (e instanceof real)));
        for (let i = 0; i < 4; i++) b.click();
        console.log(seen.join());
    "#), ["clicktrue,clicktrue,clicktrue,clicktrue"]);
}

/// The report of a refused handler keeps its fields and its event.
#[test]
fn event_lifetime_of_a_policy_report() {
    const PAGE: &str = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self'\"></head><body><button onclick=1></button><button onclick=2></button><button onclick=3></button></body>";
    for change in [
        "Object.defineProperty(Object.prototype, 'sample', { configurable: true, get() {}, set: () => { work(); } });",
        "for (const e of all) { const real = e.dispatchEvent; Object.defineProperty(e, 'dispatchEvent', { get: () => { work(); return real; } }); }",
        "const Real = SecurityPolicyViolationEvent; Object.defineProperty(window, 'SecurityPolicyViolationEvent', { configurable: true, get: () => class extends Real {} }); Object.defineProperty(Object.prototype, 'sample', { configurable: true, get() {}, set: () => { work(); } });",
    ] {
        assert_eq!(logs_while_collecting(PAGE, &format!(r#"
            const seen = [], all = [...document.querySelectorAll('button')];
            document.addEventListener('securitypolicyviolation', (e) => seen.push(e.effectiveDirective));
            {change}
            for (const e of all) e.click();
            delete Object.prototype.sample;
            console.log(seen.join());
        "#)), ["script-src-attr,script-src-attr,script-src-attr"], "{change}");
    }
}

/// What `JSON.parse` made of an import map stays alive while its members are read.
#[test]
fn event_lifetime_of_an_import_map() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, WORK);
    run(&mut env, &mut host, "Object.defineProperty(Object.prototype, 'imports', { configurable: true, get: () => { work(); } });");
    let before = host.realm().heap.collections;
    host.set_import_map(r#"{"scopes":{"/dir/":{"x":"/y.js"}}}"#).unwrap();
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    let r = host.run_script(&mut env, "console.log(import.meta.resolve('x'));", "https://example.test/dir/m.js", true);
    assert!(r.is_ok(), "{r:?}");
    assert!(env.logs.iter().any(|(_, m)| m == "https://example.test/y.js"), "{:?}", env.logs);
}

/// The sheet of a CSS module stays alive while its method is looked up.
#[test]
fn event_lifetime_of_a_css_module() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/s.css".into(), (200, "text/css".into(), "p { color: red } b { color: red }".into()));
    run(&mut env, &mut host, WORK);
    run(&mut env, &mut host, "{ const real = CSSStyleSheet.prototype.replaceSync; Object.defineProperty(CSSStyleSheet.prototype, 'replaceSync', { configurable: true, get: () => { work(); return real; } }); }");
    let before = host.realm().heap.collections;
    let r = host.run_script(&mut env, "import sheet from './s.css' with { type: 'css' }; console.log('rules', sheet.cssRules.length);", "https://example.test/dir/m.js", true);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(r.is_ok(), "{r:?}");
    assert!(env.logs.iter().any(|(_, m)| m == "rules 2"), "{:?}", env.logs);
}

/// The constructor of a storage event stays alive while the area is looked up.
#[test]
fn event_lifetime_of_a_storage_event() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, WORK);
    run(&mut env, &mut host, "{ const Real = StorageEvent, area = localStorage; Object.defineProperty(window, 'StorageEvent', { configurable: true, get: () => class extends Real {} });
        Object.defineProperty(window, 'localStorage', { configurable: true, get: () => { work(); return area; } }); }
        addEventListener('storage', (e) => console.log('storage', e.key));");
    let before = host.realm().heap.collections;
    host.deliver_storage_event(&mut env, Some("k"), None, Some("v"), "https://example.test/", true);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(env.logs.iter().any(|(_, m)| m == "storage k"), "{:?}", env.logs);
}

rabbithole_tls::thread_local!(static LEAVING: std::cell::RefCell<Option<ScriptHost>> = const { std::cell::RefCell::new(None) });

fn leave(_: &mut crate::js::Realm, _: Value, _: &[Value]) -> crate::js::JsResult<Value> {
    drop(LEAVING.take());
    Ok(Value::Undefined)
}

/// Ends the frame with the test, also a failing one.
struct Leaving;

impl Drop for Leaving {
    fn drop(&mut self) {
        drop(LEAVING.take());
    }
}

/// Runs `code` in a page that has `other`, a document of a frame, and `leave()`, which ends that frame.
fn logs_with_a_leaving_frame(html: &str, code: &str) -> Vec<String> {
    let (mut env, mut host) = setup(html);
    let mut frame_env = MockEnv::new("<body></body>");
    let mut frame = ScriptHost::new_in_agent(&mut frame_env, &host.agent());
    let other = frame.enter(&mut frame_env, |realm| realm.eval("document.implementation.createHTMLDocument('x')", "f.js").map_err(|e| realm.error_to_string(&e))).unwrap();
    host.enter(&mut env, |realm| {
        let global = realm.global();
        realm.define_method(global, "leave", 0, leave);
        realm.define_global("other", other);
        Ok(())
    }).unwrap();
    LEAVING.set(Some(frame));
    let _leaving = Leaving;
    run(&mut env, &mut host, WORK);
    run(&mut env, &mut host, "function away(e) { const d = other; other = null; Document.prototype.adoptNode.call(d, e); }");
    let before = host.realm().heap.collections;
    let out = run(&mut env, &mut host, code);
    assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
    assert!(LEAVING.with_borrow(Option::is_none), "the frame stays: nothing is tested");
    assert!(!env.errors().iter().any(|e| e.contains("internal error")), "{:?}", env.errors());
    out
}

/// An element that the parser constructs stays alive until the parser is done with it.
#[test]
fn event_lifetime_of_an_element_the_parser_constructs() {
    assert_eq!(logs_with_a_leaving_frame("<body></body>", r#"
        const errors = [];
        addEventListener('error', (e) => { e.preventDefault(); errors.push(e.error ? e.error.some : e.message); work(); });
        customElements.define('x-a', class extends HTMLElement { constructor() { super(); away(this); leave(); throw { some: 'error' }; } });
        document.write('<x-a k=1 l=2></x-a><p id=after>later</p>');
        document.close();
        console.log(errors.join(), document.getElementById('after').textContent);
    "#), ["error later"]);
}

/// What the console prints of an object stays alive while the object's accessors run.
#[test]
fn event_lifetime_of_what_the_console_prints() {
    const SOURCES: [(&str, &str); 3] = [
        ("({ get a() { return { get x() { work(); return 1; }, y: 2 }; }, b: 3 })", "{ a: { x: 1, y: 2 }, b: 3 }"),
        ("(() => { const l = [0, 0]; for (const i of [0, 1]) Object.defineProperty(l, i, { get: () => ({ get x() { work(); return i; }, y: 2 }) }); return l; })()", "[ { x: 0, y: 2 }, { x: 1, y: 2 } ]"),
        ("({ get x() { work(); return 1; }, y: 2 })", "{ x: 1, y: 2 }"),
    ];
    for (source, expected) in SOURCES {
        let (mut env, mut host) = setup("<body></body>");
        run(&mut env, &mut host, WORK);
        let before = host.realm().heap.collections;
        assert_eq!(host.eval_for_console(&mut env, source), expected);
        assert!(host.realm().heap.collections > before, "no collection: nothing is tested");
        let deadline = Instant::now() + Duration::from_secs(20);
        for source in [source.to_owned(), format!("Promise.resolve({source})")] {
            let evaluation = host.start_console_evaluation(&mut env, &source, deadline).unwrap();
            match host.poll_console_evaluation(&mut env, &evaluation, deadline).unwrap() {
                crate::console::ConsolePoll::Resolved(text) => assert_eq!(text, expected),
                _ => panic!("not settled"),
            }
        }
        assert!(env.errors().is_empty(), "{:?}", env.errors());
    }
}

/// The control of a label stays alive while its method is looked up.
#[test]
fn event_lifetime_of_the_control_of_a_label() {
    assert_eq!(logs_with_a_leaving_frame("<body><label id=l>x<input id=c></label></body>", r#"
        const seen = [];
        Object.defineProperty(document.getElementById('c'), 'click', { get: () => {
            away(document.getElementById('c'));
            leave();
            work();
            return function () { seen.push(this.localName); };
        } });
        document.getElementById('l').click();
        console.log(seen.join());
    "#), ["input"]);
}

/// An id that the host kept too long ends in an error that is logged, and the page goes on.
#[test]
fn event_lifetime_of_an_id_kept_too_long() {
    // Not run in the mode that reports every use of a freed object: this test uses some on purpose.
    if std::env::var("RH_GC_QUARANTINE").is_ok_and(|limit| limit != "0") {
        eprintln!("left out: the numbers of freed objects are held back");
        return;
    }
    use crate::host::{node_data, node_of, wrap, HeldNode, NodeRef};
    type Use = fn(&mut crate::js::Realm, ObjectId);
    let uses: [(&str, Use); 7] = [
        ("node_data", |realm, id| { node_data(realm, id); }),
        ("node_of", |realm, id| { node_of(realm, &Value::Object(id)); }),
        ("host_data", |realm, id| { realm.host_data_mut::<HeldNode>(id); }),
        ("get", |realm, id| { let _ = realm.get_str(Value::Object(id), "x"); }),
        ("invoke", |realm, id| { let _ = realm.invoke(Value::Object(id), "x", &[]); }),
        ("call", |realm, id| { let _ = realm.call(Value::Object(id), Value::Undefined, &[]); }),
        ("wrapper", |realm, id| {
            let n = NodeRef::main(rabbithole_dom::Document::ROOT);
            let real = crate::host::state().borrow_mut().wrappers.insert(n, id);
            let wrapped = wrap(realm, n);
            if let Some(real) = real { crate::host::state().borrow_mut().wrappers.insert(n, real); }
            let _ = realm.get_str(wrapped, "nodeType");
        }),
    ];
    for (name, used) in uses {
        let (mut env, mut host) = setup("<body></body>");
        let r: Result<(), String> = host.enter(&mut env, |realm| {
            let id = realm.new_object();
            realm.gc();
            assert!(realm.heap.try_get_cached(id).is_none(), "still alive: nothing is tested");
            used(realm, id);
            Ok(())
        });
        assert!(matches!(&r, Err(e) if e.contains("use of freed object")), "{name}: {r:?}");
        assert_eq!(run(&mut env, &mut host, "console.log(document.nodeType);"), ["9"], "{name}");
    }
}

/// One small step of the collector: in idle time, or under RH_GC_STRESS, where that does nothing, at the
/// safe points of a script.
pub(crate) fn collect_a_little(env: &mut MockEnv, host: &mut ScriptHost) {
    if host.realm().gc_idle_slices_work() {
        host.gc_idle(Instant::now() + Duration::from_micros(700));
    } else {
        run(env, host, "for (let i = 0; i < 100; i++);");
    }
}

/// Go on until the collection under way, if there is one, has ended.
pub(crate) fn end_collection(env: &mut MockEnv, host: &mut ScriptHost) {
    let before = host.realm().heap.collections;
    while host.realm().gc_in_progress() && host.realm().heap.collections == before {
        collect_a_little(env, host);
    }
}

/// Go on until a collection is under way.
pub(crate) fn start_collection(env: &mut MockEnv, host: &mut ScriptHost) {
    host.realm().request_idle_gc();
    while !host.realm().gc_in_progress() {
        collect_a_little(env, host);
    }
}

/// The registry of a document whose frame is gone stays usable for the page that asked for it.
#[test]
fn event_lifetime_of_the_registry_of_a_gone_frame() {
    let (mut env, mut host) = setup("<body></body>");
    let mut frame_env = MockEnv::new("<body><p id=p></p></body>");
    let mut frame = ScriptHost::new_in_agent(&mut frame_env, &host.agent());
    let node = frame.enter(&mut frame_env, |realm| {
        realm.eval("(() => { const e = document.getElementById('p'); Object.setPrototypeOf(e, null); return e; })()", "f.js").map_err(|e| realm.error_to_string(&e))
    }).unwrap();
    host.enter(&mut env, |realm| { realm.define_global("node", node); Ok(()) }).unwrap();
    run(&mut env, &mut host, r#"
        var registry = null, kept = [];
        const get = Object.getOwnPropertyDescriptor(Element.prototype, 'customElementRegistry').get;
        for (let i = 0; i < 300000; i++) kept.push({ other: i });
    "#);
    frame.retire_document(std::mem::replace(&mut frame_env.doc, rabbithole_dom::Document::new()));
    drop(frame);
    // Asked for while a collection is under way that started without it.
    end_collection(&mut env, &mut host);
    start_collection(&mut env, &mut host);
    let before = host.realm().heap.collections;
    run(&mut env, &mut host, "registry = get.call(node);");
    assert!(host.realm().gc_in_progress() && host.realm().heap.collections == before, "the collection has ended: nothing is tested");
    end_collection(&mut env, &mut host);
    assert_eq!(run(&mut env, &mut host, "console.log(registry !== null, String(registry.get('x-a')));"), ["true undefined"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// The live ranges of an agent do not end with the realm that was its first.
#[test]
fn event_lifetime_of_the_live_ranges_of_an_agent() {
    let (mut env, mut first) = setup("<body><p>one</p></body>");
    const USE: &str = "{ const r = document.createRange(); r.selectNodeContents(document.querySelector('p')); document.querySelector('p').append('!'); console.log(String(r), r.endOffset); }";
    assert_eq!(run(&mut env, &mut first, USE), ["one 1"]);
    let agent = first.agent();
    // (A realm that is alone or that runs keeps its own: there is another, and that one runs.)
    let other = agent.realm_mut().create_realm();
    drop(first);
    let realm = agent.realm_mut();
    realm.switch_realm(other);
    for _ in 0..4 {
        realm.gc();
    }
    let mut env = MockEnv::new("<body><p>two</p></body>");
    let mut next = ScriptHost::new_in_agent(&mut env, &agent);
    run(&mut env, &mut next, WORK);
    run(&mut env, &mut next, "work();");
    assert_eq!(run(&mut env, &mut next, USE), ["two 1"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

/// An internal error while a listener runs leaves no current event behind.
#[test]
fn event_lifetime_of_the_current_event_after_an_internal_error() {
    let (mut env, mut host) = setup("<body></body>");
    let r: Result<(), String> = host.enter(&mut env, |realm| {
        let event = realm.eval("new Event('x')", "e.js").map_err(|e| realm.error_to_string(&e))?.as_object().unwrap();
        let owner = realm.current_realm;
        crate::events::with_window_event(realm, owner, event, false, |_| -> () { panic!("made by the test") });
        Ok(())
    });
    assert!(r.is_err());
    assert_eq!(run(&mut env, &mut host, "console.log(window.event);"), ["undefined"]);
}

/// What a step of a realm's setup makes for the bindings to look up by name outlives a collection
/// that comes right after that step.
#[test]
fn event_lifetime_of_what_the_bindings_look_up_by_name() {
    let (mut env, mut host) = setup("<body></body>");
    let r: Result<(), String> = host.enter(&mut env, |realm| {
        for (step, install) in [
            ("node", crate::node::install as fn(&mut crate::js::Realm)),
            ("element", crate::element::install),
            ("document", crate::document::install),
            ("shadow", crate::shadow::install),
        ] {
            install(realm);
            realm.gc();
            let named: Vec<_> = crate::host::state().borrow().protos.iter().map(|(name, id)| (*name, *id)).collect();
            let gone: Vec<_> = named.into_iter().filter(|(_, id)| realm.heap.try_get_cached(*id).is_none()).collect();
            assert!(gone.is_empty(), "after {step}: {gone:?}");
        }
        Ok(())
    });
    assert!(r.is_ok(), "{r:?}");
}

/// The functions that abort a signal call into script with signals in lists, so no collection may run
/// until they return.
#[test]
fn event_lifetime_functions_that_abort_a_signal_block_the_collector() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, "var signal = AbortSignal.timeout(1000);");
    let timers: Vec<Value> = host.state.borrow().timers.iter().map(|timer| timer.callback.clone()).collect();
    assert_eq!(timers.len(), 1);
    let r: Result<(), String> = host.enter(&mut env, |realm| {
        let mut marked = Vec::new();
        for (name, function) in [
            ("the timeout of a signal", Ok(timers[0].clone())),
            ("AbortController.prototype.abort", realm.eval("AbortController.prototype.abort", "functions.js")),
            ("AbortSignal.abort", realm.eval("AbortSignal.abort", "functions.js")),
        ] {
            let mut id = function.ok().and_then(|f| f.as_object()).unwrap_or_else(|| panic!("no {name}"));
            // (The binding of an interface member calls the first value it has.)
            if let ObjectKind::Native(binding) = &realm.obj(id).kind {
                if binding.captures.len() >= 4 {
                    id = binding.captures[0].as_object().unwrap_or(id);
                }
            }
            let ObjectKind::Native(native) = &realm.obj(id).kind else { panic!("{name} is no built-in") };
            if native.gc_safe {
                marked.push(name);
            }
        }
        assert!(marked.is_empty(), "root what these hold first: {marked:?}");
        Ok(())
    });
    assert!(r.is_ok(), "{r:?}");
}
