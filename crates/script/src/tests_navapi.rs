//! Navigator and small platform APIs (js/navapi.js): console namespace,
//! the prioritized task scheduler, Web Locks, Storage Buckets, Badging, Web
//! Share, Screen Wake Lock and Notification.

use crate::tests::{permission_turn, run, setup};

/// Run a page script, then drain the timers and jobs it left due.
fn logs_of(src: &str) -> Vec<String> {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let mut out = run(&mut env, &mut host, src);
    for t in [1100.0, 1200.0, 1300.0] {
        for slice in 0..128 {
            let before = env.logs.len();
            host.run_timers(&mut env, t);
            host.run_jobs(&mut env);
            out.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
            if host.next_due().is_none_or(|due| due > t) {
                break;
            }
            assert!(slice < 127, "test did not drain its due tasks");
        }
    }
    assert!(env.errors().is_empty(), "errors: {:?}", env.errors());
    out
}

#[test]
fn console_is_a_namespace_with_counting_and_timing() {
    let out = logs_of(
        r#"
        const proto = Object.getPrototypeOf(console);
        console.log(Object.getOwnPropertyNames(proto).length, Object.getPrototypeOf(proto) === Object.prototype, Object.prototype.toString.call(console));
        const d = Object.getOwnPropertyDescriptor(console, 'log');
        console.log(d.enumerable, d.writable, d.configurable, console.log.length, console.count.length);
        console.count(); console.count({ toString() { return 'x'; } }); console.count(); console.countReset(); console.count();
        console.time('t'); console.timeLog('t', 'extra'); console.timeEnd('t');
        let threw = false;
        try { console.time({ toString() { throw new Error('conversion'); } }); } catch (e) { threw = e.message === 'conversion'; }
        console.log('threw', threw);
        "#,
    );
    assert_eq!(out[0], "0 true [object console]");
    assert_eq!(out[1], "true true true 0 0");
    assert_eq!(&out[2..5], ["default: 1", "x: 1", "default: 2"]);
    assert_eq!(out[5], "default: 1");
    assert!(out[6].starts_with("t: ") && out[6].ends_with("ms extra"), "{}", out[6]);
    assert!(out[7].starts_with("t: ") && out[7].ends_with("ms"), "{}", out[7]);
    assert_eq!(out[8], "threw true");
}

#[test]
fn scheduler_runs_tasks_by_priority_and_follows_priority_changes() {
    let out = logs_of(
        r#"
        (async () => {
          const order = [];
          const run = (id, opts) => scheduler.postTask(() => { order.push(id); }, opts);
          const c = new TaskController({ priority: 'user-blocking' });
          const composite = TaskSignal.any([], { priority: c.signal });
          await Promise.all([
            run('B1', { priority: 'background' }), run('UV1', {}), run('UB1', { priority: 'user-blocking' }),
            run('S1', { signal: composite }), run('UV2', { priority: 'user-visible' }),
            (c.setPriority('background'), run('S2', { signal: composite })),
          ]);
          console.log(order.join(), composite.priority);
          // yield() continues before other tasks of its priority.
          const o2 = [];
          let inner;
          await scheduler.postTask(async () => { o2.push('a'); const y = scheduler.yield().then(() => o2.push('y')); inner = scheduler.postTask(() => o2.push('t')); await y; });
          await inner;
          console.log(o2.join());
          // A synchronous abort inside the callback rejects the promise.
          const ac = new TaskController();
          const r = await scheduler.postTask(() => { ac.abort(); }, { signal: ac.signal }).then(() => 'resolved', (e) => e.name);
          console.log(r);
          let recursive = '';
          const rc = new TaskController();
          rc.signal.onprioritychange = () => { try { rc.setPriority('user-blocking'); } catch (e) { recursive = e.name; } };
          rc.setPriority('background');
          console.log(recursive, typeof navigator.scheduling.isInputPending(), navigator.scheduling.isInputPending());
        })().catch((e) => console.log('ERR ' + e));
        "#,
    );
    assert_eq!(out, ["UB1,UV1,UV2,B1,S1,S2 background", "a,y,t", "AbortError", "NotAllowedError boolean false"]);
}

#[test]
fn web_locks_grant_shared_requests_together_and_release_before_resolving() {
    let out = logs_of(
        r#"
        (async () => {
          const log = [];
          let release;
          const gate = new Promise((r) => { release = r; });
          const ex = navigator.locks.request('r', async () => { await gate; log.push('ex'); });
          const shared = [1, 2, 3].map((i) => navigator.locks.request('r', { mode: 'shared' }, async () => { log.push('s' + i); await null; }));
          await Promise.resolve();
          const q = await navigator.locks.query();
          log.push('held' + q.held.length + 'pending' + q.pending.length);
          release();
          await ex;
          await Promise.all(shared);
          const avail = await navigator.locks.request('r', { ifAvailable: true }, (lock) => lock !== null);
          log.push('available ' + avail);
          const stolen = navigator.locks.request('k', () => new Promise(() => {}));
          await Promise.resolve();
          const winner = navigator.locks.request('k', { steal: true }, () => 'won');
          log.push(await stolen.then(() => 'ok', (e) => e.name), await winner);
          console.log(log.join());
          console.log(await navigator.locks.query.call(null).then(() => 'resolved', (e) => e.name), navigator.locks.request.length);
        })().catch((e) => console.log('ERR ' + e));
        "#,
    );
    assert_eq!(out[0], "held1pending3,ex,s1,s2,s3,available true,AbortError,won");
    assert_eq!(out[1], "TypeError 2");
}

#[test]
fn storage_buckets_open_list_and_delete() {
    let out = logs_of(
        r#"
        (async () => {
          const m = navigator.storageBuckets;
          const bad = [];
          for (const n of ['', '_a', 'A', 'a b', 'x'.repeat(65)]) bad.push(await m.open(n).then(() => 'ok', (e) => e.name));
          const b = await m.open('b2', { durability: 'strict', expires: 5, persisted: false });
          await m.open('b1');
          console.log(bad.join(), (await m.keys()).join(), b.name, await b.durability(), await b.expires(), await b.persisted());
          await b.setExpires(9);
          const cache = await b.caches.open('c');
          await cache.put('/x', new Response('12345'));
          const est = await b.estimate();
          console.log(await b.expires(), est.usage, est.quota > 0, (await b.caches.keys()).join(), await caches.has('c'));
          await m.delete('b2');
          console.log((await m.keys()).join(), await b.persisted().then(() => 'ok', (e) => e.name));
        })().catch((e) => console.log('ERR ' + e));
        "#,
    );
    assert_eq!(out, ["TypeError,TypeError,TypeError,TypeError,TypeError b1,b2 b2 strict 5 false", "9 5 true c false", "b1 UnknownError"]);
}

#[test]
fn badging_share_and_wake_lock_follow_their_specifications() {
    let _turn = permission_turn();
    let out = logs_of(
        r#"
        (async () => {
          const bad = [];
          for (const v of [-1, NaN, Infinity, 'Foo', {}, [], Number.MAX_SAFE_INTEGER + 1]) bad.push(await navigator.setAppBadge(v).then(() => 'ok', (e) => e.name));
          const good = [];
          for (const v of [undefined, null, 3, ' 4 ', '', true, 10.6]) good.push(await navigator.setAppBadge(v));
          console.log(bad.join(), good.every((x) => x === undefined), await navigator.clearAppBadge(), navigator.setAppBadge.length);
          console.log(navigator.canShare(), navigator.canShare({}), navigator.canShare({ url: 'https://a.b/' }), navigator.canShare({ url: 'file:///x' }),
            navigator.canShare({ url: 'rel' }), navigator.canShare({ title: undefined }), navigator.canShare({ title: null }), navigator.canShare({ files: [] }),
            navigator.share.length);
          let files = 'none';
          try { navigator.canShare({ files: new File([], 'f') }); } catch (e) { files = e.name; }
          const noGesture = await navigator.share({ text: 'x' }).then(() => 'ok', (e) => e.name);
          console.log(files, noGesture);
          const wl = await navigator.wakeLock.request('screen').then(() => 'ok', (e) => e.name);
          const wt = await navigator.wakeLock.request('bogus').then(() => 'ok', (e) => e.name);
          console.log(wl, wt, typeof WakeLockSentinel, navigator.wakeLock === navigator.wakeLock, Object.prototype.toString.call(navigator.wakeLock));
        })().catch((e) => console.log('ERR ' + e));
        "#,
    );
    assert_eq!(out[0], "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError true undefined 0");
    assert_eq!(out[1], "false false true false true false true false 0");
    assert_eq!(out[2], "TypeError NotAllowedError");
    assert_eq!(out[3], "NotAllowedError TypeError function true [object WakeLock]");
}

#[test]
fn permission_decisions_reach_the_permissions_api_and_wake_lock() {
    let mut turn = permission_turn();
    turn.decide("screen-wake-lock", "granted");
    let out = logs_of(
        r#"
        (async () => {
          const st = await navigator.permissions.query({ name: 'screen-wake-lock' });
          const lock = await navigator.wakeLock.request();
          const released = new Promise((r) => { lock.onrelease = r; });
          await lock.release(); await released;
          const langs = ['', 'en', 'de-Latn-DE-1996', 'en-', 'fr-x', 'a', 'cocoa-1-bar'].map((l) => new Notification('x', { lang: l }).lang);
          console.log(st.state, lock.type, lock.released, JSON.stringify(langs), Notification.requestPermission.length);
          const silent = [new Notification('a', { silent: 1 }).silent, new Notification('a', { silent: 0 }).silent, new Notification('a').silent].join();
          let tag = ''; try { new Notification('a', { renotify: true }); } catch (e) { tag = e.name; }
          console.log(silent, tag, 'vibrate' in Notification.prototype, Notification.permission);
        })().catch((e) => console.log('ERR ' + e));
        "#,
    );
    assert_eq!(out[0], "granted screen true [\"\",\"en\",\"de-Latn-DE-1996\",\"\",\"\",\"\",\"\"] 0");
    assert_eq!(out[1], "true,false, TypeError false denied");
}

#[test]
fn page_visibility_follows_the_embedder_and_fires_visibilitychange() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    let out = run(
        &mut env,
        &mut host,
        "document.addEventListener('visibilitychange', () => console.log('change', document.hidden, document.visibilityState)); console.log(document.hidden, document.visibilityState);",
    );
    assert_eq!(out, ["false visible"]);
    let mut changes = Vec::new();
    for (t, hidden) in [(1100.0, true), (1200.0, false)] {
        crate::set_page_hidden(hidden);
        assert!(host.next_due().is_some_and(|due| due <= t), "a visibility change wakes the event loop");
        let before = env.logs.len();
        host.run_timers(&mut env, t);
        host.run_jobs(&mut env);
        changes.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
    }
    crate::set_page_hidden(false);
    assert_eq!(changes, ["change true hidden", "change false visible"]);
}

#[test]
fn document_permissions_policy_lists_features_and_follows_the_environment() {
    let out = logs_of(
        r#"
        const p = document.permissionsPolicy;
        console.log(p instanceof PermissionsPolicy, p === document.permissionsPolicy, p.allowsFeature('web-share'), p.allowsFeature('no-such-feature'),
          p.features().includes('screen-wake-lock'), p.allowedFeatures().includes('clipboard-write'), p.getAllowlistForFeature('web-share').length,
          p.getAllowlistForFeature('no-such-feature').length, Object.prototype.toString.call(p));
        "#,
    );
    assert_eq!(out, ["true true true false true true 1 0 [object PermissionsPolicy]"]);
}

#[test]
fn unloading_a_document_fires_pagehide_then_visibilitychange_then_unload() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(
        &mut env,
        &mut host,
        r#"
        addEventListener('pagehide', (e) => console.log('pagehide', e instanceof PageTransitionEvent, e.persisted, document.visibilityState));
        document.addEventListener('visibilitychange', () => console.log('visibilitychange', document.hidden, document.visibilityState));
        addEventListener('unload', () => console.log('unload', document.visibilityState));
        "#,
    );
    let mut out = Vec::new();
    for ev in ["beforeunload", "pagehide", "unload"] {
        let before = env.logs.len();
        host.dispatch_window_event(&mut env, ev);
        host.run_jobs(&mut env);
        out.extend(env.logs[before..].iter().filter(|(l, _)| l == "log").map(|(_, m)| m.clone()));
    }
    assert_eq!(out, ["pagehide true false visible", "visibilitychange true hidden", "unload hidden"]);
}

#[test]
fn only_page_listeners_and_actual_unload_work_hold_a_removed_document() {
    let (mut env, mut host) = setup("<html><body></body></html>");
    assert!(!host.has_unload_work(&env.doc));
    run(&mut env, &mut host, "const f = () => {}; addEventListener('pagehide', f);");
    assert!(host.has_unload_work(&env.doc));
    run(&mut env, &mut host, "removeEventListener('pagehide', f);");
    assert!(!host.has_unload_work(&env.doc));
    run(&mut env, &mut host, "document.addEventListener('visibilitychange', f);");
    assert!(host.has_unload_work(&env.doc));
    let (env, host) = setup("<body onunload='void 0'></body>");
    assert!(host.has_unload_work(&env.doc));
}
