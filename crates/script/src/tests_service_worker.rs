//! Service worker lifecycle runs a real script in a separate worker Realm.
use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;

fn tick(env: &mut MockEnv, host: &mut ScriptHost, turns: usize) {
    for n in 0..turns {
        env.now = 1010.0 + n as f64 * 10.0;
        let now = env.now;
        host.run_timers(env, now);
        host.run_jobs(env);
    }
}
fn logs(env: &MockEnv) -> Vec<String> { env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.clone()).collect() }

#[test]
fn service_worker_runs_install_and_activate_with_lifetime_promises() {
    let (mut env, mut host) = setup("<!doctype html><body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        console.log('isolated', typeof document, typeof window, typeof pageSecret);
        self.workerOnly = true;
        self.addEventListener('install', event => {
            console.log('install', event instanceof ExtendableEvent);
            event.waitUntil(new Promise(resolve => setTimeout(() => { console.log('install-work'); resolve(); }, 30)));
        });
        self.onactivate = event => {
            console.log('activate');
            event.waitUntil(clients.claim());
        };
    "#.into()));
    run(&mut env, &mut host, r#"
        var pageSecret = 17, states = [], registration, ready = false;
        navigator.serviceWorker.ready.then(r => { ready = true; console.log('ready', r.active.state, navigator.serviceWorker.controller === r.active); });
        navigator.serviceWorker.register('sw.js').then(r => {
            registration = r;
            console.log('registered', r.installing.state, r.scope);
            const w = r.installing;
            w.onstatechange = () => states.push(w.state);
        }).catch(e => console.log('error', e.name, e.message));
    "#);
    tick(&mut env, &mut host, 30);
    let output = logs(&env);
    assert!(output.iter().any(|s| s.ends_with("isolated undefined undefined undefined")), "{output:?}");
    assert!(output.iter().any(|s| s == "registered installing https://example.test/dir/"), "{output:?}");
    let install = output.iter().position(|s| s.ends_with("install true")).unwrap();
    let work = output.iter().position(|s| s.ends_with("install-work")).unwrap();
    let activate = output.iter().position(|s| s.ends_with("activate")).unwrap();
    assert!(install < work && work < activate, "{output:?}");
    assert!(output.iter().any(|s| s == "ready activated true"), "{output:?}");
    let result = run(&mut env, &mut host, "console.log(states.join(','), typeof workerOnly, registration.installing, registration.waiting);");
    assert_eq!(result[0], "installed,activating,activated undefined null null");
}

#[test]
fn service_worker_rejected_install_never_activates_or_controls_client() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/bad.js".into(), (200, "text/javascript".into(), "oninstall = e => e.waitUntil(Promise.reject(new Error('install failed'))); onactivate = () => console.log('must not activate');".into()));
    run(&mut env, &mut host, r#"
        var failedWorker, ready = false;
        navigator.serviceWorker.ready.then(() => ready = true);
        navigator.serviceWorker.register('bad.js').then(r => failedWorker = r.installing);
    "#);
    tick(&mut env, &mut host, 15);
    let result = run(&mut env, &mut host, r#"
        console.log(failedWorker.state, ready, navigator.serviceWorker.controller);
        navigator.serviceWorker.getRegistrations().then(r => console.log('registrations', r.length));
    "#);
    assert_eq!(result, ["redundant false null", "registrations 0"]);
    assert!(!logs(&env).iter().any(|s| s.contains("must not activate")));
}

#[test]
fn service_worker_validates_secure_origin_scope_and_script_before_running() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "console.log('must not run');".into()));
    env.fetches.insert("https://example.test/dir/text.js".into(), (200, "text/plain".into(), "console.log('must not run');".into()));
    run(&mut env, &mut host, r#"
        navigator.serviceWorker.register('https://other.test/sw.js').catch(e => console.log('origin', e.name));
        navigator.serviceWorker.register('sw.js', { scope: '/' }).catch(e => console.log('scope', e.name));
        navigator.serviceWorker.register('text.js').catch(e => console.log('mime', e.name));
        navigator.serviceWorker.register('encoded%2fscript.js').catch(e => console.log('encoded', e.name));
        navigator.serviceWorker.register('data:text/javascript,1').catch(e => console.log('scheme', e.name));
    "#);
    tick(&mut env, &mut host, 20);
    let output = logs(&env);
    for expected in ["origin SecurityError", "scope SecurityError", "mime SecurityError", "encoded TypeError", "scheme TypeError"] {
        assert!(output.iter().any(|s| s == expected), "missing {expected}: {output:?}");
    }
    assert!(!output.iter().any(|s| s.contains("must not run")));
}

#[test]
fn service_worker_secure_contexts_only_trust_real_loopback_addresses() {
    for (url, expected) in [
        ("https://example.test/", true), ("http://localhost/", true),
        ("http://127.0.0.1/", true), ("http://[::1]/", true),
        ("http://example.test/", false), ("http://127.example.test/", false),
    ] {
        assert_eq!(crate::service_worker::trustworthy(&rabbithole_net::Url::parse_absolute(url).unwrap()), expected, "{url}");
    }
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute("http://example.test/dir/page.html").unwrap();
    let mut host = ScriptHost::new(&mut env);
    let output = run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js').catch(e => console.log(e.name, isSecureContext));");
    assert_eq!(output, ["SecurityError false"]);
}

#[test]
fn service_worker_update_waits_for_clients_until_skip_waiting() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "onactivate = e => e.waitUntil(clients.claim());".into()));
    run(&mut env, &mut host, "var reg, old; navigator.serviceWorker.register('sw.js').then(r => reg = r);");
    tick(&mut env, &mut host, 15);
    run(&mut env, &mut host, "old = navigator.serviceWorker.controller;");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "oninstall = e => { console.log('update-install'); setTimeout(() => skipWaiting(), 100); }; onactivate = e => e.waitUntil(clients.claim());".into()));
    run(&mut env, &mut host, "reg.update().then(() => console.log('updated')); ");
    tick(&mut env, &mut host, 5);
    assert_eq!(run(&mut env, &mut host, "console.log(reg.waiting.state, navigator.serviceWorker.controller === old, old.state);"), ["installed true activated"]);
    tick(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(reg.waiting, reg.active.state, old.state, navigator.serviceWorker.controller === reg.active);"), ["null activated redundant true"]);
}

#[test]
fn service_worker_evaluation_errors_reject_registration_and_invalid_event_lifetime_throws() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/error.js".into(), (200, "text/javascript".into(), "throw new Error('evaluation failed');".into()));
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "try { new ExtendableEvent('install').waitUntil(Promise.resolve()); } catch (e) { console.log('lifetime', e.name); }".into()));
    run(&mut env, &mut host, "navigator.serviceWorker.register('error.js').catch(e => console.log('evaluation', e.name));");
    tick(&mut env, &mut host, 10);
    assert!(logs(&env).iter().any(|s| s == "evaluation TypeError"));
    assert_eq!(run(&mut env, &mut host, "navigator.serviceWorker.getRegistrations().then(r => console.log(r.length));"), ["0"]);
    run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js');");
    tick(&mut env, &mut host, 15);
    assert!(logs(&env).iter().any(|s| s.ends_with("lifetime InvalidStateError")));
}

#[test]
fn service_worker_cache_bytes_are_shared_with_page_and_readers_are_independent() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        oninstall = event => event.waitUntil(caches.open('worker-cache').then(cache => cache.put('asset.bin', new Response(new Uint8Array([0, 128, 255]), { status: 201, headers: { 'x-cache-test': 'worker' } }))));
    "#.into()));
    run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js');");
    tick(&mut env, &mut host, 15);
    let out = run(&mut env, &mut host, r#"
        (async () => {
            const cache = await caches.open('worker-cache');
            const response = await cache.match('asset.bin');
            console.log('cache', response.status, response.headers.get('x-cache-test'), Array.from(new Uint8Array(await response.arrayBuffer())).join(','));
            console.log('independent', Array.from(new Uint8Array(await (await caches.match('asset.bin')).arrayBuffer())).join(','));
            console.log('deleted', await caches.delete('worker-cache'), await caches.has('worker-cache'), (await caches.open('worker-cache').then(c => c.keys())).length, (await cache.keys()).length);
        })().catch(e => console.log('error', e.name, e.message));
    "#);
    assert_eq!(out, ["cache 201 worker 0,128,255", "independent 0,128,255", "deleted true false 0 1"]);
}

#[test]
fn service_worker_cache_respects_vary_search_methods_and_rejected_writes() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
        (async () => {
            const cache = await caches.open('vary');
            const en = new Request('/asset?v=1', { headers: { 'accept-language': 'en' } });
            const es = new Request('/asset?v=1', { headers: { 'accept-language': 'es' } });
            const response = new Response('english', { headers: { vary: 'Accept-Language' } });
            await cache.put(en, response);
            console.log('consumed', response.bodyUsed);
            await cache.put(es, new Response('spanish', { headers: { vary: 'Accept-Language' } }));
            console.log('vary', await (await cache.match(en)).text(), await (await cache.match(es)).text(), (await cache.keys()).length);
            console.log('query', await cache.match('/asset?v=2') === undefined, await (await cache.match(new Request('/asset?v=2', {headers:{'accept-language':'en'}}), {ignoreSearch:true})).text());
            console.log('method', await cache.match(new Request('/asset?v=1', {method:'POST'})) === undefined);
            for (const [request, response] of [['/bad', new Response('x', {status:206})], ['/bad', new Response('x', {headers:{vary:'*'}})], [new Request('/bad', {method:'POST'}), new Response('x')]]) {
                try { await cache.put(request, response); } catch(e) { console.log('rejected', e.name); }
            }
            console.log('remaining', (await cache.keys()).length, await cache.delete(en), (await cache.keys()).length);
        })().catch(e => console.log('error', e.name, e.message));
    "#);
    assert_eq!(out, ["consumed true", "vary english spanish 2", "query true english", "method true", "rejected TypeError", "rejected TypeError", "rejected TypeError", "remaining 2 true 1"]);
}

#[test]
fn service_worker_updatefound_follows_register_reactions_before_installing_is_cleared() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "oninstall = e => e.waitUntil(Promise.resolve());".into()));
    run(&mut env, &mut host, r#"
        var registration, worker, found = 0, order = [], observed = [];
        navigator.serviceWorker.register('sw.js').then(async r => {
            registration = r;
            worker = r.installing;
            order.push('registered');
            await Promise.resolve();
            await Promise.resolve();
            r.onupdatefound = () => {
                found++;
                order.push('updatefound');
                console.log('identity', r.installing === worker, r.installing.state);
                worker.onstatechange = () => observed.push(worker.state);
            };
        });
    "#);
    tick(&mut env, &mut host, 15);
    assert!(logs(&env).iter().any(|s| s == "identity true installing"));
    assert_eq!(run(&mut env, &mut host, "console.log(found, order.join(','), observed.join(','), registration.installing);"), ["1 registered,updatefound installed,activating,activated null"]);
    run(&mut env, &mut host, "registration.update(); navigator.serviceWorker.register('sw.js');");
    tick(&mut env, &mut host, 15);
    assert_eq!(run(&mut env, &mut host, "console.log(found, worker === registration.active);"), ["1 true"]);
}

#[test]
fn service_worker_unregistered_during_install_finishes_lifetime_without_activating() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "oninstall = e => e.waitUntil(new Promise(resolve => setTimeout(() => { console.log('install settled'); resolve(); }, 30))); onactivate = () => console.log('must not activate');".into()));
    run(&mut env, &mut host, r#"
        var worker, registration, ready = false;
        navigator.serviceWorker.ready.then(() => ready = true);
        navigator.serviceWorker.register('sw.js').then(r => {
            registration = r;
            worker = r.installing;
            r.unregister().then(value => console.log('removed', value));
        });
    "#);
    tick(&mut env, &mut host, 20);
    let output = logs(&env);
    assert!(output.iter().any(|s| s == "removed true"));
    assert!(output.iter().any(|s| s.ends_with("install settled")));
    assert!(!output.iter().any(|s| s.contains("must not activate")));
    assert_eq!(run(&mut env, &mut host, "console.log(worker.state, registration.installing, registration.waiting, registration.active, ready, navigator.serviceWorker.controller);"), ["redundant null null null false null"]);
}

fn drive_fetch(env: &mut MockEnv, host: &mut ScriptHost, turns: usize) {
    for _ in 0..turns { env.now += 10.0; let now = env.now; host.run_timers(env, now); host.run_jobs(env); }
}
fn controlled_worker(source: &str) -> (MockEnv, ScriptHost) {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), format!("onactivate = e => e.waitUntil(clients.claim());\n{source}")));
    run(&mut env, &mut host, "var registration; navigator.serviceWorker.register('sw.js').then(r => registration = r);");
    drive_fetch(&mut env, &mut host, 15);
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.serviceWorker.controller.state);"), ["activated"]);
    (env, host)
}

#[test]
fn service_worker_fetch_cache_and_wait_until_have_independent_lifetimes() {
    let (mut env, mut host) = controlled_worker(r#"
        oninstall = e => e.waitUntil(caches.open('assets').then(c => c.put('cached.bin', new Response(new Uint8Array([0,128,255]), {status:201, statusText:'Cached', headers:{'x-sw':'cache'}}))));
        onfetch = e => {
            e.respondWith(caches.match(e.request));
            e.waitUntil(new Promise(resolve => setTimeout(resolve, 200)).then(() => caches.open('assets').then(c => c.put('later', new Response('lifetime complete')))));
        };
    "#);
    run(&mut env, &mut host, "var result; fetch('cached.bin').then(async r => result = [r.status,r.statusText,r.headers.get('x-sw'),Array.from(new Uint8Array(await r.arrayBuffer())).join(',')].join('|'));");
    drive_fetch(&mut env, &mut host, 3);
    assert_eq!(run(&mut env, &mut host, "console.log(result); caches.match('later').then(r => console.log(r === undefined));"), ["201|Cached|cache|0,128,255", "true"]);
    drive_fetch(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "caches.match('later').then(r => r.text()).then(console.log);"), ["lifetime complete"]);
}

#[test]
fn service_worker_fetch_fallback_async_errors_and_dispatch_contract() {
    let (mut env, mut host) = controlled_worker(r#"
        addEventListener('fetch', e => {
            const path = new URL(e.request.url).pathname;
            e.handled.catch(error => console.log('handled-error', path, error.name));
            if (path.endsWith('/reject')) e.respondWith(Promise.reject(new Error('no')));
            else if (path.endsWith('/invalid')) e.respondWith(Promise.resolve({status:200}));
            else if (path.endsWith('/cancel')) e.preventDefault();
            else if (path.endsWith('/async')) e.respondWith(new Promise(resolve => setTimeout(() => resolve(new Response('async')), 30)));
            else if (path.endsWith('/once')) {
                e.respondWith(new Response('first'));
                try { e.respondWith(new Response('second')); } catch(error) { console.log('once', error.name); }
            } else if (path.endsWith('/late')) {
                e.waitUntil(new Promise(resolve => setTimeout(resolve, 20)));
                queueMicrotask(() => { try { e.respondWith(new Response('too late')); } catch(error) { console.log('late', error.name); } });
            }
        });
        addEventListener('fetch', e => console.log('second-listener', new URL(e.request.url).pathname));
    "#);
    for path in ["fallback", "late"] { env.fetches.insert(format!("https://example.test/dir/{path}"), (200, "text/plain".into(), "network".into())); }
    run(&mut env, &mut host, "var results; Promise.all(['fallback','reject','invalid','async','once','late','cancel'].map(path => fetch(path).then(r => r.text(), e => e.name))).then(r => results = r.join('|'));");
    drive_fetch(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(results);"), ["network|TypeError|TypeError|async|first|network|TypeError"]);
    let output = logs(&env);
    assert!(output.iter().any(|s| s.ends_with("once InvalidStateError")));
    assert!(output.iter().any(|s| s.ends_with("late InvalidStateError")));
    assert!(output.iter().any(|s| s.ends_with("handled-error /dir/reject NetworkError")));
    assert!(output.iter().any(|s| s.ends_with("handled-error /dir/cancel NetworkError")));
    assert!(!output.iter().any(|s| s.ends_with("second-listener /dir/once")));
    assert!(output.iter().any(|s| s.ends_with("second-listener /dir/fallback")));
}

#[test]
fn service_worker_loads_dedicated_and_shared_worker_scripts_before_delivering_messages() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = event => {
            const path = new URL(event.request.url).pathname;
            const destination = event.request.destination;
            console.log('startup', path, destination, event.request.mode);
            const script = destination === 'worker'
                ? "self.onmessage = e => postMessage('dedicated:' + e.data)"
                : "onconnect = e => { const p = e.ports[0]; p.onmessage = m => p.postMessage('shared:' + m.data); }";
            event.respondWith(new Promise(resolve => setTimeout(() => resolve(
                new Response(script, {headers: {'content-type': 'text/javascript'}})
            ), 30)));
        };
    "#);
    run(&mut env, &mut host, r#"
        var replies = [];
        const dedicated = new Worker('dedicated.js');
        dedicated.onmessage = e => replies.push(e.data);
        dedicated.postMessage('first');
        const module = new Worker('module.js', {type: 'module'});
        module.onmessage = e => replies.push(e.data);
        module.postMessage('module');
        for (const message of ['one', 'two']) {
            const shared = new SharedWorker('shared.js');
            shared.port.onmessage = e => replies.push(e.data);
            shared.port.postMessage(message);
        }
        var stopped = new Worker('stopped.js');
        stopped.onmessage = () => replies.push('unexpected');
        stopped.postMessage('discard');
    "#);
    drive_fetch(&mut env, &mut host, 1);
    run(&mut env, &mut host, "stopped.terminate();");
    drive_fetch(&mut env, &mut host, 15);
    assert_eq!(run(&mut env, &mut host, "console.log(replies.sort().join('|'));"),
               ["dedicated:first|dedicated:module|shared:one|shared:two"]);
    let output = logs(&env);
    assert!(output.iter().any(|entry| entry.ends_with("startup /dir/dedicated.js worker same-origin")));
    assert!(output.iter().any(|entry| entry.ends_with("startup /dir/module.js worker same-origin")));
    assert_eq!(output.iter().filter(|entry| entry.ends_with("startup /dir/shared.js sharedworker same-origin")).count(), 1);
}

#[test]
fn service_worker_fetch_abort_preserves_reason_and_drops_unconsumed_interceptions() {
    let (mut env, mut host) = controlled_worker("onfetch = e => { console.log('fetch-dispatched'); e.respondWith(new Promise(() => {})); };");
    let output = run(&mut env, &mut host, r#"
        var initial = new AbortController(), later = new AbortController(), during = new AbortController(), reason = {why:'stop'}, results = [];
        initial.abort(reason);
        fetch('never-initial', {signal: initial.signal}).catch(e => results.push(e === reason));
        fetch('never-later', {signal: later.signal}).catch(e => results.push(e === reason));
        fetch('never-getter', {signal:during.signal,get mode(){during.abort(reason);return 'cors';}}).catch(e => results.push(e === reason));
    "#);
    assert!(output.is_empty());
    drive_fetch(&mut env, &mut host, 2);
    run(&mut env, &mut host, "later.abort(reason);");
    drive_fetch(&mut env, &mut host, 3);
    assert_eq!(run(&mut env, &mut host, "console.log(results.join(','));"), ["true,true,true"]);
    assert_eq!(logs(&env).iter().filter(|s| s.ends_with("fetch-dispatched")).count(), 1);
    assert!(host.next_due().is_none(), "aborted request must not retain a busy pending channel");
}

#[test]
fn fetch_request_validation_takes_priority_over_abort() {
    let (mut env, mut host) = controlled_worker("onfetch = () => console.log('unexpected fetch');");
    run(&mut env, &mut host, r#"
        const early = new AbortController();
        const during = new AbortController();
        const after = new AbortController();
        early.abort('early');
        const requests = [
            fetch('not-sent', {signal: early.signal, window: {}}),
            fetch('not-sent', {signal: during.signal, mode: {toString() {
                during.abort('during');
                return 'navigate';
            }}}),
            fetch('not-sent', {signal: after.signal, mode: 'navigate'}),
        ];
        after.abort('after');
        const request = new Request('not-sent', {signal: early.signal, method: 'POST', body: 'payload'});
        const order = [];
        const aborted = fetch(request).catch(err => {
            order.push('abort');
            return err === 'early' && request.bodyUsed;
        });
        Promise.resolve().then(() => order.push('microtask'));
        Promise.all([...requests.map(p => p.then(() => false, err => err instanceof TypeError)), aborted])
            .then(results => console.log(results.join(','), order.join(',')));
    "#);
    drive_fetch(&mut env, &mut host, 3);
    let output = logs(&env);
    assert!(output.iter().any(|entry| entry.ends_with("true,true,true,true abort,microtask")));
    assert!(!output.iter().any(|entry| entry.ends_with("unexpected fetch")));
}

#[test]
fn service_worker_fetch_policy_getters_are_rooted_and_roundtrip_through_clone() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = e => e.respondWith(Promise.resolve().then(() => {
            const request = e.request.clone();
            return new Response([request.mode,request.credentials,request.redirect].join('|'));
        }));
    "#);
    run(&mut env, &mut host, r#"
        var effects = [], result;
        const options = {
            get mode() { effects.push('mode'); for(let i=0;i<500;i++) ({value:new Array(8)}); return 'same-origin'; },
            get credentials() { effects.push('credentials'); for(let i=0;i<500;i++) ({value:new Array(8)}); return 'omit'; },
            redirect:'error'
        };
        const request = new Request('policy', options);
        fetch(request).then(r => r.text()).then(t => result = t);
    "#);
    drive_fetch(&mut env, &mut host, 15);
    // RequestInit dictionary members are read in lexicographical order.
    assert_eq!(run(&mut env, &mut host, "console.log(result, effects.join(','));"), ["same-origin|omit|error credentials,mode"]);
}

#[test]
fn service_worker_old_fetch_and_wait_until_survive_replacement_and_unregister() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = e => {
            e.respondWith(new Promise(resolve => setTimeout(() => resolve(new Response('old')), 200)));
            e.waitUntil(new Promise(resolve => setTimeout(resolve, 400)).then(() => caches.open('old').then(c => c.put('finished', new Response('old-event-complete')))));
        };
    "#);
    run(&mut env, &mut host, "var old = navigator.serviceWorker.controller, result; fetch('slow').then(r => r.text()).then(t => result = t);");
    drive_fetch(&mut env, &mut host, 2);
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "skipWaiting(); onfetch = e => e.respondWith(new Response('new'));".into()));
    run(&mut env, &mut host, "registration.update();");
    drive_fetch(&mut env, &mut host, 12);
    // The replacement waits for the old worker's pending events, even with skipWaiting().
    assert_eq!(run(&mut env, &mut host, "console.log(old.state, typeof result, registration.waiting.state);"), ["activated undefined installed"]);
    drive_fetch(&mut env, &mut host, 60);
    assert_eq!(run(&mut env, &mut host, "console.log(result, old.state); caches.match('finished').then(r => r.text()).then(console.log);"), ["old redundant", "old-event-complete"]);
    run(&mut env, &mut host, "registration.unregister(); fetch('next').then(r => r.text()).then(console.log);");
    drive_fetch(&mut env, &mut host, 3);
    assert!(logs(&env).iter().any(|s| s == "new"));
}

#[test]
fn service_worker_fetch_waits_for_activation_without_falling_through_to_network() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        onactivate = e => { e.waitUntil(clients.claim()); e.waitUntil(new Promise(resolve => setTimeout(resolve, 200))); };
        onfetch = e => e.respondWith(new Response('after-activation'));
    "#.into()));
    run(&mut env, &mut host, "var response; navigator.serviceWorker.oncontrollerchange = () => fetch('activation-pending').then(r => r.text()).then(t => response = t); navigator.serviceWorker.register('sw.js');");
    drive_fetch(&mut env, &mut host, 15);
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.serviceWorker.controller.state, typeof response);"), ["activating undefined"]);
    drive_fetch(&mut env, &mut host, 20);
    assert_eq!(run(&mut env, &mut host, "console.log(response);"), ["after-activation"]);
}

#[test]
fn service_worker_abort_signal_reaches_request_clone_and_delayed_forwarding() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = event => {
            const requests = [event.request, event.request.clone(), new Request(event.request)];
            event.request.signal.addEventListener('abort', () => console.log('worker-abort', event.request.signal.aborted, event.request.signal.reason.tag));
            event.respondWith(new Promise(() => {}));
            setTimeout(() => {
                for (const request of requests) fetch(request).then(() => console.log('must not forward'), error => console.log('forward-aborted', error === event.request.signal.reason, error.tag));
            }, 100);
        };
    "#);
    run(&mut env, &mut host, "var controller = new AbortController(), reason = {tag:'original', nested:[1,2]}, preserved; fetch('no-network', {signal:controller.signal}).catch(error => preserved = error === reason);");
    drive_fetch(&mut env, &mut host, 2);
    run(&mut env, &mut host, "controller.abort(reason);");
    drive_fetch(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(preserved);"), ["true"]);
    let output = logs(&env);
    assert!(output.iter().any(|s| s.ends_with("worker-abort true original")), "{output:?}");
    assert_eq!(output.iter().filter(|s| s.ends_with("forward-aborted true original")).count(), 3, "{output:?}");
    assert!(!output.iter().any(|s| s.contains("must not forward")));
    assert!(host.next_due().is_none());
}

#[test]
fn aborted_fetch_wait_until_survives_skip_waiting_and_unregister() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = event => {
            event.respondWith(new Promise((resolve,reject) => event.request.signal.addEventListener('abort',()=>reject(event.request.signal.reason))));
            event.waitUntil(new Promise(resolve => {
                function poll() { caches.match('release-gate').then(response => { if(response)resolve();else setTimeout(poll,10); }); }
                poll();
            }).then(()=>caches.open('lifetime').then(cache=>cache.put('after-abort',new Response('completed old event')))));
        };
    "#);
    run(&mut env,&mut host,"var controller=new AbortController(), reason={stop:true};fetch('old-event',{signal:controller.signal}).catch(()=>{});var old=navigator.serviceWorker.controller;");
    drive_fetch(&mut env,&mut host,2);
    run(&mut env,&mut host,"controller.abort(reason);");
    drive_fetch(&mut env,&mut host,2);
    env.fetches.insert("https://example.test/dir/sw.js".into(),(200,"text/javascript".into(),"skipWaiting();onfetch=e=>e.respondWith(new Response('new'));".into()));
    run(&mut env,&mut host,"registration.update();");drive_fetch(&mut env,&mut host,15);
    assert_eq!(run(&mut env,&mut host,"console.log(old.state, navigator.serviceWorker.controller===old);registration.unregister();caches.open('lifetime').then(cache=>cache.put('release-gate',new Response('release')));"),["activated true"]);
    drive_fetch(&mut env,&mut host,25);
    assert_eq!(run(&mut env,&mut host,"caches.match('after-abort').then(response=>response ? response.text() : 'missing').then(console.log);"),["completed old event"]);
}

#[test]
fn navigation_mode_cannot_be_acquired_through_public_request_properties_or_init() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/forbidden".into(), (200, "text/plain".into(), "unexpected network".into()));
    let output = run(&mut env, &mut host, r#"
        try { new Request('forbidden', {mode:'navigate'}); } catch(error) { console.log('constructor', error.name); }
        const forged=new Request('forbidden');
        Object.defineProperty(forged,'mode',{value:'navigate',configurable:true});
        fetch(forged).then(()=>console.log('forged ignored'),error=>console.log('forged',error.name));
        fetch('forbidden',{mode:'navigate'}).then(()=>console.log('unexpected success'),error=>console.log('init',error.name));
    "#);
    assert_eq!(output, ["constructor TypeError", "init TypeError", "forged ignored"]);
}

#[test]
fn cache_quota_replacement_rejects_without_losing_binary_response() {
    let (mut env, mut host) = setup("<body></body>");
    host.service_workers.as_ref().unwrap().set_cache_storage_limits(crate::CacheStorageLimits { max_total_bytes: 8192, max_origin_bytes: 2048, max_entries: 8, max_caches: 4 }).unwrap();
    let output = run(&mut env, &mut host, r#"
      let cache, failure;
      caches.open('quota').then(c=>{cache=c;return c.put('entry',new Response(new Uint8Array([0,128,255]),{status:203,statusText:'Stored',headers:{'x-version':'old'}}));})
        .then(()=>cache.put('entry',new Response(new Uint8Array(3000))))
        .then(()=>console.log('unexpected success'),error=>{failure=error;return cache.match('entry');})
        .then(response=>Promise.all([response.status,response.statusText,response.headers.get('x-version'),response.arrayBuffer()]))
        .then(values=>console.log(failure.name,failure.code,failure instanceof DOMException,values[0],values[1],values[2],Array.from(new Uint8Array(values[3])).join(',')));
    "#);
    assert_eq!(output,["QuotaExceededError 22 true 203 Stored old 0,128,255"]);
}

#[test]
fn cache_add_all_over_quota_is_atomic_and_deletion_reclaims_entry_budget() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/first".into(),(200,"text/plain".into(),"new first".into()));
    env.fetches.insert("https://example.test/dir/second".into(),(200,"text/plain".into(),"z".repeat(3000)));
    let registry=host.service_workers.as_ref().unwrap().clone();
    registry.set_cache_storage_limits(crate::CacheStorageLimits { max_total_bytes:8192,max_origin_bytes:2048,max_entries:8,max_caches:4 }).unwrap();
    let output=run(&mut env,&mut host,r#"
      let quotaCache;
      caches.open('batch').then(cache=>{quotaCache=cache;return cache.put('first',new Response('old first'));})
        .then(()=>quotaCache.addAll(['first','second']))
        .then(()=>console.log('unexpected success'),error=>{
          console.log(error.name);
          return Promise.all([quotaCache.match('first').then(r=>r.text()),quotaCache.match('second')]);
        }).then(values=>console.log(values[0],values[1]===undefined));
    "#);
    assert_eq!(output,["QuotaExceededError","old first true"]);
    let before=registry.cache_storage_usage(&env.url);
    assert!(registry.set_cache_storage_limits(crate::CacheStorageLimits { max_total_bytes:0,max_origin_bytes:0,max_entries:0,max_caches:0 }).is_err());
    assert_eq!(registry.cache_storage_usage(&env.url),before,"failed reconfiguration preserves data and budgets");
    assert_eq!(run(&mut env,&mut host,"quotaCache.delete('first').then(console.log);"),["true"]);
    let after=registry.cache_storage_usage(&env.url);
    assert_eq!(after.entries,0);assert!(after.total_bytes<before.total_bytes);
    assert_eq!(run(&mut env,&mut host,"quotaCache.put('small',new Response('fits')).then(()=>quotaCache.match('small')).then(r=>r.text()).then(console.log);"),["fits"]);
}

#[test]
fn storage_manager_reports_volatile_persistence_asynchronously_and_denies_persistence_permission() {
    let (mut env, mut host) = setup("<body></body>");
    let output = run(&mut env, &mut host, r#"
      let synchronous=true;
      const persisted=navigator.storage.persisted(), persist=navigator.storage.persist();
      console.log(persisted instanceof Promise,persist instanceof Promise);
      Promise.all([persisted,persist,navigator.permissions.query({name:'persistent-storage'})])
        .then(values=>console.log(synchronous,values[0],values[1],values[2].state));
      synchronous=false;
    "#);
    assert_eq!(output,["true true","false false false denied"]);
}

#[test]
fn storage_manager_rejects_opaque_and_untrustworthy_origins_through_promises() {
    for input in ["data:text/html,opaque", "http://insecure.example.test/page"] {
        let (mut env, mut host)=setup("<body></body>");
        env.url=rabbithole_net::Url::parse_absolute(input).unwrap();
        let output=run(&mut env,&mut host,r#"
          let synchronous=true;
          Promise.all(['persist','persisted'].map(method=>navigator.storage[method]()
            .then(()=> 'unexpected success',error=>error.name+':'+synchronous)))
            .then(values=>console.log(values.join(',')));
          synchronous=false;
        "#);
        assert_eq!(output,["TypeError:false,TypeError:false"],"{input}");
    }
}

/// Like `tick`, but the clock keeps moving forward from the current time.
fn advance(env: &mut MockEnv, host: &mut ScriptHost, turns: usize) {
    for _ in 0..turns {
        env.now = env.now.max(1000.0) + 10.0;
        let now = env.now;
        host.run_timers(env, now);
        host.run_jobs(env);
    }
}

const ECHO_WORKER: &str = r#"
    self.addEventListener('install', e => e.waitUntil(skipWaiting()));
    self.addEventListener('activate', e => e.waitUntil(clients.claim()));
    self.addEventListener('message', e => {
        console.log('sw-message', e instanceof ExtendableMessageEvent, e.source instanceof WindowClient, e.source.type, e.source.frameType, e.origin, JSON.stringify(e.data), e.ports.length);
        if (e.data && e.data.cmd === 'port') { e.ports[0].postMessage({ echo: e.data.value, bytes: e.data.bytes.length }); return; }
        if (e.data && e.data.cmd === 'reply') {
            e.waitUntil(clients.matchAll().then(list => {
                console.log('sw-clients', list.length, list[0].id === e.source.id, list[0].url === e.source.url);
                for (const c of list) c.postMessage({ hello: c.id === e.source.id }, []);
            }));
        }
        if (e.data && e.data.cmd === 'source') e.source.postMessage('direct');
    });
"#;

#[test]
fn service_worker_messages_reach_worker_realm_and_reply_through_transferred_port() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), ECHO_WORKER.into()));
    run(&mut env, &mut host, r#"
        var reply = null;
        navigator.serviceWorker.register('sw.js').then(r => {
            const ch = new MessageChannel();
            ch.port1.onmessage = e => { reply = e.data; console.log('port-reply', JSON.stringify(e.data), e.ports.length); };
            r.installing.postMessage({ cmd: 'port', value: 'ping', bytes: new Uint8Array([1, 2, 3]) }, [ch.port2]);
        });
    "#);
    advance(&mut env, &mut host, 30);
    let output = logs(&env);
    assert!(output.iter().any(|s| s.ends_with(r#"sw-message true true window top-level https://example.test {"cmd":"port","value":"ping","bytes":{"0":1,"1":2,"2":3}} 1"#)), "{output:?}");
    assert!(output.iter().any(|s| s == r#"port-reply {"echo":"ping","bytes":3} 0"#), "{output:?}");
}

#[test]
fn service_worker_client_messages_wait_for_the_client_message_queue() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), ECHO_WORKER.into()));
    run(&mut env, &mut host, r#"
        var got = [], changes = 0;
        navigator.serviceWorker.addEventListener('controllerchange', () => changes++);
        navigator.serviceWorker.addEventListener('message', e => got.push([JSON.stringify(e.data), e.source === navigator.serviceWorker.controller, e.origin, e instanceof MessageEvent, e.lastEventId].join('|')));
        navigator.serviceWorker.register('sw.js');
    "#);
    advance(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(changes, navigator.serviceWorker.controller.state, document.readyState);"), ["1 activated loading"]);
    run(&mut env, &mut host, "navigator.serviceWorker.controller.postMessage({ cmd: 'reply' });");
    advance(&mut env, &mut host, 10);
    assert!(logs(&env).iter().any(|s| s.ends_with("] sw-clients 1 true true")), "{:?}", logs(&env));
    // The document is still parsing and nothing enabled the queue.
    assert_eq!(run(&mut env, &mut host, "console.log(got.length);"), ["0"]);
    run(&mut env, &mut host, "navigator.serviceWorker.startMessages();");
    advance(&mut env, &mut host, 5);
    assert_eq!(run(&mut env, &mut host, "console.log(got.join(';'));"), [r#"{"hello":true}|true|https://example.test|true|"#]);
    // Setting onmessage also starts the queue; e.source.postMessage reaches the same client.
    run(&mut env, &mut host, "navigator.serviceWorker.onmessage = e => console.log('onmessage', e.data); navigator.serviceWorker.controller.postMessage({ cmd: 'source' });");
    advance(&mut env, &mut host, 10);
    assert!(logs(&env).iter().any(|s| s == "onmessage direct"), "{:?}", logs(&env));
}

#[test]
fn service_worker_queued_client_messages_flush_at_dom_content_loaded() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), ECHO_WORKER.into()));
    run(&mut env, &mut host, "var got = []; navigator.serviceWorker.addEventListener('message', e => got.push(e.data.hello)); navigator.serviceWorker.register('sw.js');");
    advance(&mut env, &mut host, 30);
    run(&mut env, &mut host, "navigator.serviceWorker.controller.postMessage({ cmd: 'reply' });");
    advance(&mut env, &mut host, 10);
    assert_eq!(run(&mut env, &mut host, "console.log(got.length);"), ["0"]);
    host.document_ready(&mut env);
    advance(&mut env, &mut host, 5);
    assert_eq!(run(&mut env, &mut host, "console.log(got.join(','));"), ["true"]);
}

#[test]
fn service_worker_messaging_validates_clones_clients_queries_and_redundant_targets() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        self.onmessage = e => {
            if (e.data === 'query') e.waitUntil((async () => {
                const controlled = await clients.matchAll();
                const all = await clients.matchAll({ includeUncontrolled: true, type: 'all' });
                const workers = await clients.matchAll({ type: 'worker', includeUncontrolled: true });
                const byId = await clients.get(e.source.id), missing = await clients.get('nope');
                let bad = 'none';
                try { await clients.matchAll({ type: 'tab' }); } catch (err) { bad = err.name; }
                let ctor = 'none';
                try { new Client(); } catch (err) { ctor = err.name; }
                const ev = new ExtendableMessageEvent('message', { data: 1, ports: [] });
                console.log('query', controlled.length, all.length, workers.length, byId instanceof WindowClient, missing, bad, ctor, ev.data, ev.source, Object.isFrozen(ev.ports), typeof clients.openWindow);
            })());
        };
    "#.into()));
    run(&mut env, &mut host, "var reg; navigator.serviceWorker.register('sw.js').then(r => reg = r);");
    advance(&mut env, &mut host, 30);
    let output = run(&mut env, &mut host, r#"
        try { reg.active.postMessage(() => 1); } catch (e) { console.log('clone', e.name); }
        try { reg.active.postMessage(); } catch (e) { console.log('arity', e.name); }
        reg.active.postMessage('query');
    "#);
    assert_eq!(output[..2], ["clone DataCloneError", "arity TypeError"]);
    advance(&mut env, &mut host, 10);
    assert!(logs(&env).iter().any(|s| s.ends_with("] query 0 1 0 true undefined TypeError TypeError 1 null true function")), "{:?}", logs(&env));
    // No controller: messaging APIs stay inert rather than throwing.
    assert_eq!(run(&mut env, &mut host, "console.log(navigator.serviceWorker.controller, typeof navigator.serviceWorker.startMessages());"), ["null undefined"]);
    run(&mut env, &mut host, "var old = reg.active; reg.unregister().then(() => { old.postMessage('query'); console.log('posted', old.state); });");
    advance(&mut env, &mut host, 10);
    let output = logs(&env);
    assert_eq!(output.iter().filter(|s| s.contains("] query ")).count(), 1, "{output:?}");
}

#[test]
fn service_worker_messages_carry_ports_inside_data_and_detach_transferred_buffers() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        var port;
        self.onmessage = e => { if ('port' in e.data) port = e.data.port; };
        self.addEventListener('message', e => {
            if ('value' in e.data) port.postMessage('Acking value: ' + e.data.value + ' ' + (port === e.ports[0] || e.ports.length === 0));
            if ('bytes' in e.data) port.postMessage(new TextDecoder().decode(e.data.bytes));
        });
    "#.into()));
    run(&mut env, &mut host, r#"
        var acks = [], detached = null, stray = null;
        navigator.serviceWorker.register('sw.js').then(r => {
            const ch = new MessageChannel(), worker = r.installing;
            ch.port1.onmessage = e => acks.push(e.data);
            worker.postMessage({ port: ch.port2 }, [ch.port2]);
            worker.postMessage({ value: 1 });
            const bytes = new TextEncoder().encode('hi');
            worker.postMessage({ bytes }, [bytes.buffer]);
            detached = bytes.byteLength;
            try { worker.postMessage({ port: new MessageChannel().port1 }); } catch (e) { stray = e.name; }
        });
    "#);
    advance(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(acks.join('|'), detached, stray);"), ["Acking value: 1 true|hi 0 DataCloneError"]);
}

/// A worker's fetch() records its resource timing entry under the URL
/// resolved against the worker's location (there is no document to take a
/// base URL from).
#[test]
fn service_worker_fetch_resolves_resource_urls_without_a_document() {
    let (mut env, mut host) = setup("<!doctype html><body></body>");
    env.fetches.insert("https://example.test/dir/data.txt".into(), (200, "text/plain".into(), "data".into()));
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), r#"
        self.addEventListener('install', event => {
            event.waitUntil(fetch('data.txt').then(r => r.text()).then(t => new Promise(resolve => setTimeout(() => {
                console.log('fetched', t, typeof performance.getEntriesByType === 'function' ? performance.getEntriesByType('resource').map(e => e.name).join() : 'no timing');
                resolve();
            }, 5)), e => console.log('failed', e)));
        });
    "#.into()));
    run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js');");
    tick(&mut env, &mut host, 30);
    let output = logs(&env);
    let line = output.iter().find(|s| s.contains("fetched") || s.contains("failed")).unwrap_or_else(|| panic!("{output:?} {:?}", env.errors()));
    assert!(line.ends_with("fetched data https://example.test/dir/data.txt"), "{line}");
}

#[test]
fn service_worker_register_of_the_same_script_is_a_no_op_but_a_new_update_mode_updates() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "onactivate = e => e.waitUntil(clients.claim());".into()));
    run(&mut env, &mut host, "var reg; navigator.serviceWorker.register('sw.js').then(r => reg = r);");
    tick(&mut env, &mut host, 15);
    // Changed bytes: register() of the same script and mode must not fetch them.
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), "console.log('new bytes');".into()));
    run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js').then(r => console.log('same', r === reg, reg.installing, reg.waiting));");
    tick(&mut env, &mut host, 15);
    assert!(logs(&env).iter().any(|s| s == "same true null null"), "{:?}", logs(&env));
    run(&mut env, &mut host, "navigator.serviceWorker.register('sw.js', { updateViaCache: 'none' }).then(r => console.log('mode', r === reg, reg.updateViaCache, !!reg.installing));");
    tick(&mut env, &mut host, 15);
    assert!(logs(&env).iter().any(|s| s == "mode true none true"), "{:?}", logs(&env));
}

#[test]
fn service_worker_waits_for_pending_extended_events_of_the_old_worker_before_activating() {
    let (mut env, mut host) = setup("<body></body>");
    let old = "var release; onactivate = e => e.waitUntil(clients.claim()); onmessage = e => { if (e.data === 'hold') e.waitUntil(new Promise(r => release = r)); else if (e.data === 'go') release(); };";
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), old.into()));
    run(&mut env, &mut host, "var reg; navigator.serviceWorker.register('sw.js').then(r => reg = r);");
    tick(&mut env, &mut host, 15);
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), format!("/* v2 */ oninstall = () => skipWaiting(); {old}")));
    run(&mut env, &mut host, "reg.active.postMessage('hold'); reg.update();");
    advance(&mut env, &mut host, 20);
    assert_eq!(run(&mut env, &mut host, "console.log(reg.waiting && reg.waiting.state, reg.active.state);"), ["installed activated"]);
    run(&mut env, &mut host, "reg.active.postMessage('go');");
    advance(&mut env, &mut host, 20);
    assert_eq!(run(&mut env, &mut host, "console.log(reg.waiting, reg.active.state);"), ["null activated"]);
}

#[test]
fn service_worker_posts_ports_to_itself_through_its_registration() {
    let (mut env, mut host) = setup("<body></body>");
    let worker = r#"
        onactivate = e => e.waitUntil(clients.claim());
        onmessage = e => {
            if (e.data.start) {
                const ch = new MessageChannel();
                ch.port1.onmessage = m => e.data.start.postMessage(m.data);
                self.registration.active.postMessage({ ping: ch.port2 }, [ch.port2]);
            } else if (e.data.ping) e.data.ping.postMessage('pong-from-self');
        };
    "#;
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), worker.into()));
    run(&mut env, &mut host, r#"
        navigator.serviceWorker.register('sw.js').then(r => navigator.serviceWorker.ready).then(r => {
            const ch = new MessageChannel();
            ch.port1.onmessage = e => console.log('got', e.data);
            r.active.postMessage({ start: ch.port2 }, [ch.port2]);
        });
    "#);
    advance(&mut env, &mut host, 40);
    assert!(logs(&env).iter().any(|s| s == "got pong-from-self"), "{:?}", logs(&env));
}

// Response metadata is the engine's own record, never a page property.

#[test]
fn service_worker_ignores_page_properties_shadowing_response_metadata() {
    let (mut env, mut host) = controlled_worker(r#"
        onfetch = event => {
            const response = new Response('body', { status: 201, statusText: 'Made', headers: { 'x-real': '1' } });
            for (const [name, value] of Object.entries({ url: 'https://other.test/x', status: 404, statusText: 'No', type: 'cors', redirected: true, headers: new Headers({ 'x-real': '2' }) }))
                Object.defineProperty(response, name, { value });
            event.respondWith(event.request.url.endsWith('cloned') ? response.clone() : response);
        };
    "#);
    run(&mut env, &mut host, r#"
        var seen = [];
        for (const path of ['direct', 'cloned']) fetch(path).then(async r => seen.push([r.url, r.status, r.statusText, r.type, r.redirected, r.headers.get('x-real'), await r.text()].join(' ')), e => seen.push(e.name));
    "#);
    drive_fetch(&mut env, &mut host, 10);
    assert_eq!(run(&mut env, &mut host, "console.log(seen.sort().join('|'));"),
        ["https://example.test/dir/cloned 201 Made basic false 1 body|https://example.test/dir/direct 201 Made basic false 1 body"]);
}

#[test]
fn service_worker_worker_script_origin_is_not_taken_from_page_data() {
    let (mut env, mut host) = controlled_worker(r#"
        const script = "postMessage(self.location.href)";
        const make = () => {
            const response = new Response(script, { headers: { 'content-type': 'text/javascript' } });
            Object.defineProperty(response, 'url', { value: 'https://other.test/dir/w.js' });
            return response;
        };
        onfetch = event => {
            const path = new URL(event.request.url).pathname;
            if (path.endsWith('direct.js')) event.respondWith(make());
            else if (path.endsWith('cloned.js')) event.respondWith(make().clone());
            else if (path.endsWith('cached.js')) event.respondWith(caches.open('w').then(async cache => {
                await cache.put(event.request, make());
                return cache.match(event.request);
            }));
            else if (path.endsWith('redirected.js')) event.respondWith(Response.redirect('https://other.test/dir/w.js'));
        };
    "#);
    env.fetches.insert("https://other.test/dir/w.js".into(), (200, "text/javascript".into(), "postMessage(self.location.href)".into()));
    run(&mut env, &mut host, r#"
        var replies = [];
        for (const name of ['direct', 'cloned', 'cached', 'redirected']) {
            const worker = new Worker(name + '.js');
            worker.onmessage = e => replies.push(name + ' ' + e.data);
            worker.onerror = () => replies.push(name + ' error');
        }
    "#);
    drive_fetch(&mut env, &mut host, 30);
    assert_eq!(run(&mut env, &mut host, "console.log(replies.sort().join('|'));"),
        ["cached https://example.test/dir/cached.js|cloned https://example.test/dir/cloned.js|direct https://example.test/dir/direct.js|redirected error"]);
}

#[test]
fn service_worker_cached_responses_keep_their_recorded_metadata() {
    let (mut env, mut host) = setup("<body></body>");
    env.fetches.insert("https://example.test/dir/data.txt".into(), (203, "text/plain".into(), "data".into()));
    let out = run(&mut env, &mut host, r#"
        (async () => {
            const cache = await caches.open('meta');
            await cache.put('data.txt', await fetch('data.txt'));
            const r = await cache.match('data.txt');
            console.log(r.url, r.status, r.ok, r.type, r.redirected, r.headers.get('x-test'), Object.keys(r).length);
            const copy = r.clone();
            console.log(copy.url, copy.type, await copy.text(), await r.text());
        })().catch(e => console.log('error', e.name, e.message));
    "#);
    assert_eq!(out, ["https://example.test/dir/data.txt 203 true basic false yes 0", "https://example.test/dir/data.txt basic data data"]);
}

#[test]
fn service_worker_replies_with_the_bytes_of_its_own_streams() {
    let (mut env, mut host) = controlled_worker(r#"
        const make = () => new Response(new ReadableStream({
            start(c) { c.enqueue(new Uint8Array([111, 110, 101])); setTimeout(() => { c.enqueue(new Uint8Array([44, 116, 119, 111])); c.close(); }, 20); },
        }), { status: 201, headers: { 'x-made': 'here' } });
        onfetch = event => {
            const path = new URL(event.request.url).pathname;
            if (path.endsWith('direct')) event.respondWith(make());
            else if (path.endsWith('cloned')) { const r = make(); event.respondWith(r.clone()); event.waitUntil(r.text()); }
            else if (path.endsWith('failed')) event.respondWith(new Response(new ReadableStream({ start(c) { c.error(new Error('no')); } })));
        };
    "#);
    run(&mut env, &mut host, r#"
        var seen = [];
        for (const path of ['direct', 'cloned', 'failed']) fetch(path).then(async r => seen.push([path, r.status, r.headers.get('x-made'), await r.text()].join(' ')), e => seen.push(path + ' ' + e.name));
    "#);
    drive_fetch(&mut env, &mut host, 20);
    assert_eq!(run(&mut env, &mut host, "console.log(seen.sort().join('|'));"),
        ["cloned 201 here one,two|direct 201 here one,two|failed TypeError"]);
}

#[test]
fn service_worker_reply_streams_are_limited_and_end_with_the_request() {
    let (mut env, mut host) = controlled_worker(r#"
        const note = name => caches.open('notes').then(c => c.put(name, new Response('yes')));
        const answers = {
            endless: () => new ReadableStream({ pull(c) { c.enqueue(new Uint8Array(1 << 20)); }, cancel() { note('endless'); } }),
            silent: () => new ReadableStream({ start(c) { c.enqueue(new Uint8Array(3)); }, cancel(reason) { note('silent-' + reason); } }),
        };
        onfetch = event => {
            const make = answers[new URL(event.request.url).pathname.split('/').pop()];
            if (make) event.respondWith(new Response(make()));
        };
    "#);
    run(&mut env, &mut host, r#"
        var seen = [], abort = new AbortController();
        fetch('endless').then(() => seen.push('answered'), e => seen.push('endless ' + e.name));
        fetch('silent', { signal: abort.signal }).then(() => seen.push('answered'), e => seen.push('silent ' + e));
    "#);
    drive_fetch(&mut env, &mut host, 60);
    assert_eq!(run(&mut env, &mut host, "console.log(seen.join('|'));"), ["endless TypeError"]);
    run(&mut env, &mut host, "abort.abort('enough');");
    drive_fetch(&mut env, &mut host, 10);
    assert_eq!(run(&mut env, &mut host, "console.log(seen.join('|'));"), ["endless TypeError|silent enough"]);
    assert_eq!(run(&mut env, &mut host, "caches.open('notes').then(c => c.keys()).then(k => console.log(k.map(r => r.url.split('/').pop()).sort().join()));"),
        ["endless,silent-enough"], "the worker's streams were cancelled");
    assert!(host.next_due().is_none(), "nothing keeps reading");
}

#[test]
fn service_worker_reply_stream_ends_when_its_page_goes_away() {
    let (mut first, mut first_host) = controlled_worker(r#"
        onfetch = event => {
            if (event.request.url.endsWith('silent')) event.respondWith(new Response(new ReadableStream({
                start(c) { c.enqueue(new Uint8Array(3)); },
                cancel() { return caches.open('notes').then(c => c.put('cancelled', new Response('yes'))); },
            })));
        };
    "#);
    let mut second = MockEnv::new("<body></body>");
    second.url = first.url.clone();
    second.service_worker_registry = first.service_worker_registry.clone().or_else(|| first_host.service_workers.clone());
    second.fetches = first.fetches.clone();
    let mut second_host = ScriptHost::new(&mut second);
    run(&mut second, &mut second_host, "fetch('silent');");
    for _ in 0..10 {
        drive_fetch(&mut second, &mut second_host, 1);
        drive_fetch(&mut first, &mut first_host, 1);
    }
    let noted = "caches.match('cancelled').then(r => console.log(!!r));";
    assert_eq!(run(&mut first, &mut first_host, noted), ["false"]);
    drop(second_host);
    drive_fetch(&mut first, &mut first_host, 10);
    assert_eq!(run(&mut first, &mut first_host, noted), ["true"]);
}
