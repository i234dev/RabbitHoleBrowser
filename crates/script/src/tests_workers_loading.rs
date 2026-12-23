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

/// A module whose export `f` returns 42.
const ANSWER_MODULE: &str = "new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0,65,42,11]))";

#[test]
fn webassembly_modules_are_cloned_within_the_agent_cluster() {
    let (mut env, mut host) = setup("");
    script(&mut env, "echo.js", "text/javascript", r#"
      const answer = (m) => m instanceof WebAssembly.Module ? new WebAssembly.Instance(m).exports.f() : String(m);
      onmessage = e => {
        const inner = new Worker('nested.js');
        inner.onmessage = r => postMessage([answer(e.data.a), e.data.a === e.data.b, r.data, e.data.a]);
        inner.postMessage(e.data.a);
      };
    "#);
    script(&mut env, "nested.js", "text/javascript", "onmessage = e => WebAssembly.instantiate(e.data).then(i => postMessage(i.exports.f()));");
    run(&mut env, &mut host, &format!(r#"
      const m = {ANSWER_MODULE};
      const call = (x) => new WebAssembly.Instance(x).exports.f();
      const copy = structuredClone(m);
      console.log('local', copy !== m, call(copy), WebAssembly.Module.exports(copy)[0].name);
      const channel = new MessageChannel();
      channel.port2.onmessage = e => console.log('port', call(e.data));
      channel.port1.postMessage(m);
      addEventListener('message', e => console.log('window', call(e.data)));
      postMessage(m, '*');
      const bc = new BroadcastChannel('modules');
      new BroadcastChannel('modules').onmessage = e => console.log('broadcast', call(e.data));
      bc.postMessage(m);
      const w = new Worker('echo.js');
      w.onmessage = e => console.log('worker', e.data[0], e.data[1], e.data[2], call(e.data[3]));
      w.postMessage({{ a: m, b: m }});
    "#));
    until_log(&mut env, &mut host, "worker ");
    until_log(&mut env, &mut host, "broadcast ");
    until_log(&mut env, &mut host, "window ");
    let observed = until_log(&mut env, &mut host, "port ");
    for expected in ["local true 42 f", "port 42", "window 42", "broadcast 42", "worker 42 true 42 42"] {
        assert!(observed.iter().any(|l| l == expected), "{expected:?}: {observed:?}");
    }
}

#[test]
fn a_shared_worker_is_another_agent_cluster_for_webassembly_modules() {
    let (mut env, mut host) = setup("");
    script(&mut env, "s.js", "text/javascript", r#"
      onconnect = c => {
        const port = c.ports[0];
        port.onmessage = () => port.postMessage('received');
        port.onmessageerror = () => port.postMessage('messageerror');
      };
    "#);
    run(&mut env, &mut host, &format!(r#"
      const w = new SharedWorker('s.js');
      w.port.onmessage = e => console.log('r', e.data);
      w.port.postMessage({ANSWER_MODULE});
    "#));
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r messageerror"), "{observed:?}");
}

#[test]
fn values_without_serialization_steps_throw_data_clone_error() {
    let (mut env, mut host) = setup("");
    run(&mut env, &mut host, &format!(r#"
      const kind = (f) => {{ try {{ f(); return 'ok'; }} catch (e) {{ return e.name; }} }};
      const m = {ANSWER_MODULE};
      const values = [
        new WebAssembly.Instance(m), new WebAssembly.Memory({{ initial: 1 }}),
        new WebAssembly.Memory({{ initial: 1, maximum: 1, shared: true }}),
        new WebAssembly.Table({{ element: 'anyfunc', initial: 1 }}), new WebAssembly.Global({{ value: 'i32' }}, 1),
        new WebAssembly.Tag({{ parameters: [] }}), new SharedArrayBuffer(4), new Response(), new Headers(),
      ];
      console.log('values', values.map((v) => kind(() => structuredClone({{ v }}))).join(','));
      // StructuredSerializeForStorage refuses what postMessage accepts.
      // No realm is cross-origin isolated, so none may send shared memory.
      console.log('isolated', self.crossOriginIsolated, kind(() => postMessage(new SharedArrayBuffer(1), '*')));
      console.log('storage', kind(() => history.pushState(m, '')), kind(() => history.replaceState({{ m }}, '')), kind(() => structuredClone(m)));
    "#));
    let observed = until_log(&mut env, &mut host, "storage ");
    let values = format!("values {}", ["DataCloneError"; 9].join(","));
    assert!(observed.iter().any(|l| *l == values), "{observed:?}");
    assert!(observed.iter().any(|l| l == "isolated false DataCloneError"), "{observed:?}");
    assert!(observed.iter().any(|l| l == "storage DataCloneError DataCloneError ok"), "{observed:?}");
}

/// Deserializing a module is not a compilation by script.
#[test]
fn cloning_a_module_does_not_consult_the_content_security_policy() {
    let (mut env, mut host) = setup("");
    run(&mut env, &mut host, &format!(r#"
      const m = {ANSWER_MODULE};
      const meta = document.createElement('meta');
      meta.httpEquiv = 'Content-Security-Policy';
      meta.content = "script-src 'self'";
      document.head.appendChild(meta);
      let compile = 'ok';
      try {{ {ANSWER_MODULE}; }} catch (e) {{ compile = e.constructor.name; }}
      console.log('r', compile, new WebAssembly.Instance(structuredClone(m)).exports.f());
    "#));
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r CompileError 42"), "{observed:?}");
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

/// The bytes of `ANSWER_MODULE` with `value` (under 64) in place of 42.
fn answer_bytes(value: u8) -> [u8; 34] {
    [0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0,65,value,11]
}

#[test]
fn a_page_cannot_change_which_objects_are_modules() {
    let (mut env, mut host) = setup("");
    run(&mut env, &mut host, &format!(r#"
      const m = {ANSWER_MODULE};
      const Module = WebAssembly.Module, proto = Module.prototype;
      WebAssembly.Module = function () {{ return {{ fake: true }}; }};
      WebAssembly.Module.prototype = {{}};
      Object.defineProperty(Module, Symbol.hasInstance, {{ value: () => true }});
      Object.defineProperty(WebAssembly.Module, Symbol.hasInstance, {{ value: () => true }});
      Object.defineProperty(proto, Symbol.toStringTag, {{ value: 'Object' }});
      Object.setPrototypeOf(m, Object.prototype);
      const copy = structuredClone(m);
      console.log('module', Object.getPrototypeOf(copy) === proto, new WebAssembly.Instance(copy).exports.f());
      const dressed = Object.create(proto); dressed.a = 1;
      console.log('dressed', JSON.stringify(structuredClone(dressed)), Object.getPrototypeOf(structuredClone(dressed)) === Object.prototype);
      console.log('forged', JSON.stringify(structuredClone({{ t: 'wm', id: 0, v: '00000000000000000000000000000000' }})));
    "#));
    let observed = logs(&env);
    for expected in ["module true 42", "dressed {\"a\":1} true", "forged {\"t\":\"wm\",\"id\":0,\"v\":\"00000000000000000000000000000000\"}"] {
        assert!(observed.iter().any(|l| l == expected), "{expected:?}: {observed:?}");
    }
}

/// Whether the decoder of `host`'s realm resolves a Module record naming `handle`.
fn decodes_handle(env: &mut MockEnv, host: &mut ScriptHost, handle: &str) -> bool {
    use rabbithole_js::Value;
    let api = host.state.borrow().protos["__frames_api"];
    let record = Value::str(&format!(r#"{{"t":"wm","id":0,"v":"{handle}"}}"#));
    let mut decoded = false;
    host.enter(env, |realm| {
        let deserialize = realm.get_str(Value::Object(api), "deserialize").unwrap();
        decoded = realm.call(deserialize, Value::Undefined, &[record]).is_ok();
    });
    decoded
}

#[test]
fn a_module_handle_means_nothing_outside_its_agent_cluster() {
    let at = |url: &str| {
        let mut env = MockEnv::new("");
        env.url = rabbithole_net::Url::parse_absolute(url).unwrap();
        let host = ScriptHost::new(&mut env);
        (env, host)
    };
    let (mut env, mut sender) = at("https://sender.handles.test/");
    run(&mut env, &mut sender, &format!("structuredClone({ANSWER_MODULE});"));
    let cluster = sender.state.borrow().agent_cluster.clone();
    let bytes = &answer_bytes(42);
    let handle = cluster.handle_of(bytes).expect("kept under a handle");
    assert!(handle.len() > 33 && handle.as_bytes()[32] == b'-', "{handle}");
    let (mut _env, mut same_site) = at("https://other.handles.test/");
    let (mut _env2, mut other_site) = at("https://elsewhere.test/");
    let (mut _env3, mut other_scheme) = at("http://sender.handles.test/");
    assert!(decodes_handle(&mut _env, &mut same_site, &handle));
    assert!(!decodes_handle(&mut _env2, &mut other_site, &handle));
    assert!(!decodes_handle(&mut _env3, &mut other_scheme, &handle));
    assert!(!decodes_handle(&mut env, &mut sender, "00000000000000000000000000000000"));
    // Documents with an opaque origin share with nothing, each other included.
    let (mut one_env, mut one) = at("data:text/html,a");
    let (mut _two_env, mut two) = at("data:text/html,a");
    run(&mut one_env, &mut one, &format!("structuredClone({ANSWER_MODULE});"));
    let opaque = one.state.borrow().agent_cluster.handle_of(bytes).expect("kept");
    assert!(decodes_handle(&mut one_env, &mut one, &opaque));
    assert!(!decodes_handle(&mut _two_env, &mut two, &opaque));
    assert!(!decodes_handle(&mut env, &mut sender, &opaque));
    // The table goes with the last realm of the cluster.
    let weak = std::sync::Arc::downgrade(&cluster);
    drop((cluster, sender));
    assert!(weak.upgrade().is_some(), "the other window of the site still holds it");
    drop(same_site);
    assert!(weak.upgrade().is_none());
}

/// The script of a data: worker is served by the embedder's fetch.
fn data_script(env: &mut MockEnv, url: &str, body: &str) {
    let key = rabbithole_net::Url::parse_absolute(url).expect("a data: URL").to_string();
    env.fetches.insert(key, (200, "text/javascript".into(), body.into()));
}

/// A dedicated worker is in its owner's agent cluster however its script is
/// addressed (a data: one has an opaque origin).
#[test]
fn a_module_reaches_data_url_blob_url_and_module_workers() {
    let (mut env, mut host) = setup("");
    let body = "onmessage = e => postMessage(new WebAssembly.Instance(e.data).exports.f()); onmessageerror = () => postMessage('messageerror');";
    data_script(&mut env, "data:text/javascript,worker", body);
    script(&mut env, "m.js", "text/javascript", &format!("export const module = true; {body}"));
    run(&mut env, &mut host, &format!(r#"
      const m = {ANSWER_MODULE};
      const blob = URL.createObjectURL(new Blob([{body:?}], {{ type: 'text/javascript' }}));
      for (const [name, url, options] of [['data', 'data:text/javascript,worker'], ['blob', blob], ['module', 'm.js', {{ type: 'module' }}]]) {{
        const w = new Worker(url, options);
        w.onmessage = e => console.log('r', name, e.data);
        w.onerror = e => console.log('r', name, 'error', e.message);
        w.postMessage(m);
      }}
    "#));
    let expected = ["r data 42", "r blob 42", "r module 42"];
    let deadline = Instant::now() + Duration::from_secs(5);
    while logs(&env).len() < expected.len() && Instant::now() < deadline {
        until_log(&mut env, &mut host, "r ");
    }
    let observed = logs(&env);
    for line in expected {
        assert!(observed.iter().any(|l| l == line), "{line:?}: {observed:?}");
    }
}

#[test]
fn many_modules_posted_to_a_worker_are_counted_once_each() {
    // A registrable domain of its own (a cluster is per site): no other test's
    // modules are in this table.
    let mut env = MockEnv::new("");
    env.url = rabbithole_net::Url::parse_absolute("https://count-modules.test/dir/page.html").unwrap();
    let mut host = ScriptHost::new(&mut env);
    env.fetches.insert("https://count-modules.test/dir/count.js".into(), (200, "text/javascript".into(), r#"
      let n = 0, sum = 0;
      onmessage = e => { sum += new WebAssembly.Instance(e.data).exports.f(); if (++n === 1000) postMessage(sum); };
    "#.into()));
    // 500 different modules (a custom section holds the number), each sent twice.
    run(&mut env, &mut host, r#"
      const head = [0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0,65,1,11];
      const w = new Worker('count.js');
      w.onmessage = e => console.log('r', e.data);
      for (let i = 0; i < 500; i++) {
        const m = new WebAssembly.Module(new Uint8Array(head.concat([0, 3, 0, i & 127, i >> 7])));
        w.postMessage(m);
        w.postMessage(m);
      }
    "#);
    let observed = until_log(&mut env, &mut host, "r ");
    assert!(observed.iter().any(|l| l == "r 1000"), "{observed:?}");
    let cluster = host.state.borrow().agent_cluster.clone();
    assert_eq!(cluster.module_bytes(), 500 * 39);
}

#[test]
fn a_terminated_worker_lets_go_of_its_agent_cluster() {
    // Also a registrable domain of its own: its holders are counted.
    let mut env = MockEnv::new("");
    env.url = rabbithole_net::Url::parse_absolute("https://release-modules.test/dir/page.html").unwrap();
    let mut host = ScriptHost::new(&mut env);
    for (name, body) in [("d.js", "postMessage('up');"), ("s.js", "onconnect = c => c.ports[0].postMessage('up');")] {
        env.fetches.insert(format!("https://release-modules.test/dir/{name}"), (200, "text/javascript".into(), body.into()));
    }
    let own = host.state.borrow().agent_cluster.clone();
    let before = std::sync::Arc::strong_count(&own);
    run(&mut env, &mut host, "var w = new Worker('d.js'); w.onmessage = () => console.log('r up');");
    until_log(&mut env, &mut host, "r up");
    assert_eq!(std::sync::Arc::strong_count(&own), before + 1, "a dedicated worker is in its owner's cluster");
    run(&mut env, &mut host, "w.terminate();");
    host.pump_workers(&mut env, 1000.0);
    assert_eq!(std::sync::Arc::strong_count(&own), before);
    // A shared worker has a cluster of its own, which goes with its owner.
    run(&mut env, &mut host, "var s = new SharedWorker('s.js'); s.port.onmessage = () => console.log('s up');");
    until_log(&mut env, &mut host, "s up");
    let other = std::sync::Arc::downgrade(&host.last_worker_cluster().expect("the shared worker"));
    assert!(other.upgrade().is_some_and(|c| !std::sync::Arc::ptr_eq(&c, &own)));
    drop(host);
    assert!(other.upgrade().is_none());
}
