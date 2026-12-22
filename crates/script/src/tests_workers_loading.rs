//! Worker loading and options: script MIME types, load failures versus
//! runtime errors, WorkerOptions validation, SharedWorker option mismatch,
//! worker global exposure, cross-realm BroadcastChannel and message cloning.
use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;
use std::time::{Duration, Instant};

fn logs(env: &MockEnv) -> Vec<String> {
    env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.clone()).collect()
}

fn until_log(env: &mut MockEnv, host: &mut ScriptHost, prefix: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        env.now += 1.0;
        let now = env.now;
        host.run_timers(env, now);
        host.run_jobs(env);
        let current = logs(env);
        if current.iter().any(|line| line.starts_with(prefix)) {
            return current;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("did not reach {prefix:?}: {:?}", env.logs);
}

fn script(env: &mut MockEnv, name: &str, mime: &str, body: &str) {
    env.fetches.insert(format!("https://example.test/dir/{name}"), (200, mime.into(), body.into()));
}

#[test]
fn import_scripts_requires_a_script_mime_type_and_parses_every_url_first() {
    let (mut env, mut host) = setup("");
    script(&mut env, "ok.js", "application/javascript", "self.ran1 = 1;");
    script(&mut env, "plain.js", "text/plain", "self.ran2 = 1;");
    script(&mut env, "csv.js", "text/csv; charset=utf-8", "self.ran2 = 1;");
    script(&mut env, "param.js", "text/ecmascript", "self.ran4 = 1;");
    script(&mut env, "w.js", "text/javascript", r#"
      var out = [];
      for (const url of ['ok.js', 'plain.js', 'csv.js', 'param.js']) {
        try { importScripts(url); out.push('ok'); } catch (e) { out.push(e.name); }
      }
      try { importScripts('ok.js', 'http://foo bar'); } catch (e) { out.push(e.name); }
      postMessage(out.join(',') + ':' + typeof self.ran2);
    "#);
    run(&mut env, &mut host, "new Worker('w.js').onmessage = e => console.log('r', e.data);");
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r ok,NetworkError,NetworkError,ok,SyntaxError:undefined"), "{observed:?}");
}

#[test]
fn importscripts_is_a_type_error_in_a_module_worker() {
    let (mut env, mut host) = setup("");
    script(&mut env, "m.js", "text/javascript", "try { importScripts('x.js'); postMessage('none'); } catch (e) { postMessage(e.name); }");
    run(&mut env, &mut host, "new Worker('m.js', { type: 'module' }).onmessage = e => console.log('r', e.data);");
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r TypeError"), "{observed:?}");
}

#[test]
fn a_worker_that_fails_to_load_gets_a_plain_event_and_a_thrown_error_an_error_event() {
    let (mut env, mut host) = setup("");
    script(&mut env, "syntax.js", "text/javascript", "1 + ;");
    script(&mut env, "throws.js", "text/javascript", "throw new Error('boom');");
    script(&mut env, "text.js", "text/plain", "postMessage(1)");
    run(&mut env, &mut host, r#"
      const report = (name) => (e) => { e.preventDefault(); console.log('e', name, e.constructor === Event ? 'Event' : e.constructor === ErrorEvent ? 'ErrorEvent' : '?'); };
      new Worker('syntax.js').onerror = report('syntax');
      new Worker('throws.js').onerror = report('throws');
      new Worker('text.js').onerror = report('text');
      new Worker('missing.js').onerror = report('missing');
      new Worker('syntax.js', { type: 'module' }).onerror = report('module');
    "#);
    let observed = until_log(&mut env, &mut host, "e module ");
    let mut got: Vec<&str> = observed.iter().map(|s| s.as_str()).filter(|s| s.starts_with("e ")).collect();
    got.sort();
    assert_eq!(got, ["e missing Event", "e module Event", "e syntax Event", "e text Event", "e throws ErrorEvent"], "{observed:?}");
}

#[test]
fn worker_options_are_validated() {
    let (mut env, mut host) = setup("");
    script(&mut env, "w.js", "text/javascript", "");
    run(&mut env, &mut host, r#"
      const kind = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
      console.log('r', [
        kind(() => new Worker('w.js', { type: '' })),
        kind(() => new Worker('w.js', { type: 'unknown' })),
        kind(() => new Worker('w.js', { credentials: 'bad' })),
        kind(() => new Worker('w.js', 5)),
        kind(() => new Worker()),
        kind(() => new SharedWorker()),
        kind(() => new SharedWorker('w.js', { type: 'x' })),
        kind(() => new SharedWorker('w.js', 1)),
        kind(() => new Worker('w.js', { type: 'module', credentials: 'omit' })),
      ].join(','));
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,ok,ok"), "{observed:?}");
}

#[test]
fn shared_worker_names_are_coerced_and_options_must_match() {
    let (mut env, mut host) = setup("");
    script(&mut env, "s.js", "text/javascript", "onconnect = e => e.ports[0].postMessage(name);");
    run(&mut env, &mut host, r#"
      const a = new SharedWorker('s.js', 1);
      a.port.onmessage = e => console.log('name', e.data);
      const b = new SharedWorker('s.js', { name: '1', type: 'module' });
      b.onerror = () => console.log('mismatch');
      b.port.onmessage = () => console.log('wrongly connected');
    "#);
    let observed = until_log(&mut env, &mut host, "mismatch");
    assert!(observed.iter().any(|l| l == "mismatch"), "{observed:?}");
    let observed = until_log(&mut env, &mut host, "name ");
    assert!(observed.iter().any(|l| l == "name 1"), "{observed:?}");
    assert!(!observed.iter().any(|l| l == "wrongly connected"), "{observed:?}");
}

#[test]
fn a_worker_global_exposes_no_window_members() {
    let (mut env, mut host) = setup("");
    script(&mut env, "g.js", "text/javascript", r#"
      const names = ['open', 'stop', 'getComputedStyle', 'closed', 'innerWidth', 'status', 'length', 'Image', 'Option', 'Audio', 'UIEvent', 'MouseEvent', 'KeyboardEvent', 'DOMImplementation', 'XPathEvaluator'];
      postMessage(names.filter((n) => n in self).join(','));
    "#);
    run(&mut env, &mut host, "new Worker('g.js').onmessage = e => console.log('r', JSON.stringify(e.data));");
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r \"\""), "{observed:?}");
}

#[test]
fn broadcast_channels_reach_dedicated_workers_and_back() {
    let (mut env, mut host) = setup("");
    script(&mut env, "b.js", "text/javascript", r#"
      const c = new BroadcastChannel('chan');
      c.onmessage = e => { if (e.data === 'from page') c.postMessage('from worker'); };
      postMessage('ready');
    "#);
    run(&mut env, &mut host, r#"
      const page = new BroadcastChannel('chan');
      page.onmessage = e => console.log('page got', e.data);
      const w = new Worker('b.js');
      w.onmessage = () => page.postMessage('from page');
    "#);
    let observed = until_log(&mut env, &mut host, "page got ");
    assert!(observed.iter().any(|l| l == "page got from worker"), "{observed:?}");
}

#[test]
fn a_closed_message_port_cannot_be_transferred_and_fires_no_close_event() {
    let (mut env, mut host) = setup("");
    run(&mut env, &mut host, r#"
      const c1 = new MessageChannel(), c2 = new MessageChannel();
      let closeEvents = 0;
      c1.port2.addEventListener('close', () => closeEvents++);
      c1.port1.close();
      let name = 'none';
      try { c2.port1.postMessage(null, [c1.port1]); } catch (e) { name = e.name; }
      c2.port1.postMessage(null, [c1.port2]);
      setTimeout(() => console.log('r', name, closeEvents, 'onclose' in MessagePort.prototype), 20);
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r DataCloneError 0 false"), "{observed:?}");
}

#[test]
fn worker_messages_keep_error_causes_bigint_objects_and_array_properties() {
    let (mut env, mut host) = setup("");
    script(&mut env, "echo.js", "text/javascript", "onmessage = e => postMessage(e.data);");
    run(&mut env, &mut host, r#"
      const w = new Worker('echo.js');
      const arr = [1, 2]; arr.extra = 'bar';
      w.onmessage = (e) => {
        const [err, big, empty, array] = e.data;
        console.log('r', err.cause, typeof big, big instanceof BigInt, 'message' in empty && Object.hasOwn(empty, 'message'), array.extra, array.length);
      };
      w.postMessage([new Error('m', { cause: 'my cause' }), Object(5n), new Error(), arr]);
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r my cause object true false bar 2"), "{observed:?}");
}

#[test]
fn blocked_static_import_of_a_module_worker_reports_the_violation_and_fails_the_load() {
    let html = "<!doctype html><head><meta http-equiv=Content-Security-Policy content=\"script-src 'self' 'unsafe-inline'\"></head>";
    let (mut env, mut host) = setup(html);
    script(&mut env, "m.js", "text/javascript", "import 'https://other.test/dep.js'; postMessage('ran');");
    env.fetches.insert("https://other.test/dep.js".into(), (200, "text/javascript".into(), "".into()));
    run(&mut env, &mut host, r#"
      const seen = [];
      document.addEventListener('securitypolicyviolation', e => seen.push(e.effectiveDirective + ' ' + e.blockedURI));
      const w = new Worker('m.js', { type: 'module' });
      w.onmessage = () => console.log('r message');
      w.onerror = () => setTimeout(() => console.log('r error ' + seen.join(',')), 50);
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r error worker-src https://other.test/dep.js"), "{observed:?}");
}

#[test]
fn worker_and_shared_worker_interface_objects_have_length_one() {
    let (mut env, mut host) = setup("");
    let out = run(&mut env, &mut host, "console.log(Worker.length, SharedWorker.length);");
    assert_eq!(out, vec!["1 1".to_string()]);
}

#[test]
fn a_webassembly_import_object_is_an_object_or_omitted() {
    let (mut env, mut host) = setup("");
    run(&mut env, &mut host, r#"
      const bytes = new Uint8Array([0,97,115,109,1,0,0,0]);
      const m = new WebAssembly.Module(bytes);
      const kind = (run) => new Promise((resolve) => resolve(run())).then(() => 'ok', (e) => e.name);
      Promise.all([null, true, 1, '', undefined, {}].flatMap((v) => [
        kind(() => new WebAssembly.Instance(m, v)), kind(() => WebAssembly.instantiate(m, v)), kind(() => WebAssembly.instantiate(bytes, v)),
      ])).then((r) => console.log('r', r.join()));
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    let expected = format!("r {},{}", ["TypeError"; 12].join(","), ["ok"; 6].join(","));
    assert!(observed.iter().any(|l| *l == expected), "{observed:?}");
}
