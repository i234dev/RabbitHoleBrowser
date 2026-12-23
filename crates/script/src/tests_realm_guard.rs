//! A page replaces every global, prototype method, accessor and symbol it can
//! reach. No function of the page may then receive an internal record, the
//! encoded form of a message or a key's bytes, and ordinary results must not
//! change.
use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;
use std::time::{Duration, Instant};

/// Replaces what a script can replace and lists in `seen` every internal value
/// one of the replacements receives.
const TAMPER: &str = r#"
var seen = [];
function tamper() {
  const g = globalThis;
  const apply = Reflect.apply, construct = Reflect.construct, ownKeys = Reflect.ownKeys;
  const descriptor = Object.getOwnPropertyDescriptor, define = Object.defineProperty, protoOf = Object.getPrototypeOf;
  const uncurry = Function.prototype.bind.bind(Function.prototype.call);
  const indexOf = uncurry(String.prototype.indexOf);
  const typedLength = uncurry(descriptor(protoOf(Uint8Array.prototype), 'length').get);
  const typedName = uncurry(descriptor(protoOf(Uint8Array.prototype), Symbol.toStringTag).get);
  const P = Proxy;
  let busy = false;
  const note = (what) => { seen[seen.length] = what; };
  const look = (what, v) => {
    if (typeof v === 'string') {
      if (indexOf(v, 'MARKER') >= 0 && (indexOf(v, '"t":') >= 0 || indexOf(v, '"d":') >= 0)) note(what + ':text');
    } else if (v !== null && typeof v === 'object') {
      if (typedName(v) === 'Uint8Array' && typedLength(v) === 16) {
        let sevens = true;
        for (let i = 0; i < 16; i++) if (v[i] !== 7) sevens = false;
        if (sevens) note(what + ':key-bytes');
      } else if (protoOf(v) === null && (descriptor(v, 't') || descriptor(v, 'd'))) note(what + ':record');
      else if (descriptor(v, 'raw') && descriptor(v, 'usages')) note(what + ':key-record');
    }
  };
  const report = (what, self, args) => {
    if (busy) return;
    busy = true;
    look(what, self);
    for (let i = 0; i < args.length; i++) look(what, args[i]);
    busy = false;
  };
  const spy = (what, f) => {
    const s = { m() { report(what, this, arguments); return apply(f, this, arguments); } }.m;
    return s;
  };
  const targets = [Object, Object.prototype, Array, Array.prototype, String.prototype, Number.prototype, Map.prototype,
    Set.prototype, WeakMap.prototype, WeakSet.prototype, Function.prototype, Promise.prototype, Date.prototype,
    RegExp.prototype, Error.prototype, JSON, Reflect, protoOf(Uint8Array.prototype), protoOf(Uint8Array),
    ArrayBuffer.prototype, DataView.prototype, EventTarget.prototype, MessageEvent.prototype, Blob.prototype,
    MessagePort.prototype, BroadcastChannel.prototype, DOMException.prototype, protoOf([][Symbol.iterator]()),
    protoOf(new Map()[Symbol.iterator]()), protoOf(new Set()[Symbol.iterator]())];
  const skip = ['constructor', 'prototype', 'name', 'length', 'caller', 'callee', 'arguments', 'postMessage', Symbol.hasInstance];
  const names = [];
  for (let i = 0; i < targets.length; i++) {
    const keys = ownKeys(targets[i]);
    for (let j = 0; j < keys.length; j++) {
      let skipped = false;
      for (let s = 0; s < skip.length; s++) if (keys[j] === skip[s]) skipped = true;
      if (!skipped) names[names.length] = [targets[i], keys[j]];
    }
  }
  for (let i = 0; i < names.length; i++) {
    const target = names[i][0], key = names[i][1], d = descriptor(target, key);
    if (typeof d.value === 'function' && (d.writable || d.configurable)) {
      try { define(target, key, { value: spy(String(key), d.value), writable: d.writable, configurable: d.configurable, enumerable: d.enumerable }); } catch (e) {}
    } else if (d.configurable && (d.get || d.set)) {
      try { define(target, key, { get: d.get && spy(String(key), d.get), set: d.set && spy(String(key), d.set), configurable: true, enumerable: d.enumerable }); } catch (e) {}
    }
  }
  const members = ['t', 'v', 'd', 'id', 'k', 'b', 'x', 'm', 'w', 'h', 'raw', 'kind', 'ports', 'state', 'secret', 'seed',
    'handle', 'point', 'algorithmObject', 'usagesObject', 'platform', 'transferables', 'cryptoKey', 'offscreen',
    'windowMessageTransfer', 'encodeRecord', 'then', 'toJSON', 'response', 'record', 'entries'];
  for (let i = 0; i < members.length; i++) {
    const key = members[i];
    if (descriptor(Object.prototype, key)) continue;
    define(Object.prototype, key, {
      configurable: true,
      get() { report('get ' + key, this, []); return undefined; },
      set(value) { report('set ' + key, this, [value]); define(this, key, { value, writable: true, enumerable: true, configurable: true }); },
    });
  }
  const globals = ['Object', 'Array', 'Map', 'Set', 'WeakMap', 'Uint8Array', 'ArrayBuffer', 'MessageEvent',
    'MessageChannel', 'DOMException', 'Blob', 'Promise', 'String', 'Number', 'Date', 'Error'];
  for (let i = 0; i < globals.length; i++) {
    const name = globals[i], original = g[name];
    if (!original) continue;
    g[name] = new P(original, {
      construct(t, a, n) { report('new ' + name, undefined, a); return construct(t, a, n); },
      apply(t, self, a) { report(name, self, a); return apply(t, self, a); },
    });
  }
  const stringify = JSON.stringify, parse = JSON.parse;
  g.JSON = { stringify: spy('stringify', stringify), parse: spy('parse', parse) };
}
function sample() {
  const data = { secret: 'MARKER', list: [1, -0, NaN, , 'MARKER'], map: new Map([['MARKER', 1]]), set: new Set(['MARKER']),
    date: new Date(0), bytes: new Uint8Array([1, 2, 3]), error: new TypeError('MARKER'), big: 5n, nested: { a: {} } };
  data.self = data;
  return data;
}
function describe(x) {
  let map = '', set = '';
  x.map.forEach((v, k) => { map += k + '=' + v; });
  x.set.forEach((v) => { set += v; });
  return [x.secret, x.list.length, 1 / x.list[1], x.list[2], 3 in x.list, x.list[4], map, set, x.date.getTime(),
    x.bytes[0] + x.bytes[1] + x.bytes[2], x.error.name, x.error.message, typeof x.big, x.self === x].join();
}
"#;

const DESCRIBED: &str = "MARKER,5,-Infinity,NaN,false,MARKER,MARKER=1,MARKER,0,6,TypeError,MARKER,bigint,true";

fn logs(env: &MockEnv) -> Vec<String> {
    env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.clone()).collect()
}

fn until_logs(env: &mut MockEnv, host: &mut ScriptHost, count: usize, prefix: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        env.now += 1.0;
        let now = env.now;
        host.run_timers(env, now);
        host.run_jobs(env);
        let found: Vec<String> = logs(env).into_iter().filter(|l| l.starts_with(prefix)).collect();
        if found.len() >= count {
            return found;
        }
        assert!(Instant::now() < deadline, "missing {prefix:?}: {:?}", env.logs);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn check(env: &mut MockEnv, host: &mut ScriptHost, script: &str, cases: &[&str]) {
    run(env, host, TAMPER);
    run(env, host, script);
    let mut got = until_logs(env, host, cases.len(), "case ");
    got.sort();
    let mut expected: Vec<String> = cases.iter().map(|case| format!("case {case} {DESCRIBED}")).collect();
    expected.sort();
    assert_eq!(got, expected, "{:?}", env.logs);
    assert_eq!(run(env, host, "console.log('seen', seen.join());"), ["seen "]);
}

#[test]
fn tampered_realm_clone_within_a_document() {
    let (mut env, mut host) = setup("<body></body>");
    check(&mut env, &mut host, r#"
      const clone = structuredClone, data = sample();
      const channel = new MessageChannel(), near = new BroadcastChannel('n'), far = new BroadcastChannel('n');
      tamper();
      const done = (name, value) => console.log('case', name, describe(value));
      done('clone', clone(data));
      channel.port2.onmessage = (e) => done('port', e.data);
      channel.port1.postMessage(data);
      far.onmessage = (e) => done('broadcast', e.data);
      near.postMessage(data);
      history.pushState(data, '');
      done('history', history.state);
      addEventListener('message', (e) => done('window', e.data));
      postMessage(data, '*');
    "#, &["clone", "port", "broadcast", "history", "window"]);
}

#[test]
fn tampered_realm_indexeddb() {
    let (mut env, mut host) = setup("<body></body>");
    check(&mut env, &mut host, r#"
      const data = sample();
      tamper();
      const open = indexedDB.open('guard', 1);
      open.onupgradeneeded = () => open.result.createObjectStore('s').put(data, 1);
      open.onsuccess = () => {
        const get = open.result.transaction('s').objectStore('s').get(1);
        get.onsuccess = () => {
          console.log('case', 'stored', describe(get.result));
          open.result.close();
          const again = indexedDB.open('guard', 1);
          again.onsuccess = () => {
            const second = again.result.transaction('s').objectStore('s').get(1);
            second.onsuccess = () => console.log('case', 'reopened', describe(second.result));
          };
        };
      };
    "#, &["stored", "reopened"]);
}

#[test]
fn tampered_realm_workers_and_transferred_ports() {
    let (mut env, mut host) = setup("<body></body>");
    let worker = format!(r#"{TAMPER}
      tamper();
      onmessage = (e) => {{
        const port = e.ports[0];
        port.onmessage = (m) => port.postMessage([m.data, seen.join()]);
        postMessage([e.data, seen.join()], []);
      }};
    "#);
    env.fetches.insert("https://example.test/dir/echo.js".into(), (200, "text/javascript".into(), worker));
    check(&mut env, &mut host, r#"
      const data = sample(), worker = new Worker('echo.js'), channel = new MessageChannel();
      tamper();
      const done = (name, value) => console.log('case', name, value[1] === '' ? describe(value[0]) : 'worker saw ' + value[1]);
      channel.port1.onmessage = (e) => done('port', e.data);
      worker.onmessage = (e) => { done('worker', e.data); channel.port1.postMessage(data); };
      worker.postMessage(data, [channel.port2]);
    "#, &["worker", "port"]);
}

#[test]
fn tampered_realm_crypto_keys() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const clone = structuredClone, subtle = crypto.subtle, raw = new Uint8Array(16).fill(7);
      const iv = new Uint8Array(16), report = (name) => (e) => console.log('case', name, e.name || e);
      subtle.importKey('raw', raw, 'AES-CBC', false, ['encrypt']).then((key) => {
        tamper();
        Array.prototype.includes = () => true;
        const copy = clone(key);
        const tasks = [
          subtle.exportKey('raw', key).then(() => 'exported', (e) => e.name),
          subtle.exportKey('jwk', copy).then(() => 'exported', (e) => e.name),
          subtle.decrypt({ name: 'AES-CBC', iv }, key, new Uint8Array(32)).then(() => 'decrypted', (e) => e.name),
          subtle.encrypt({ name: 'AES-CBC', iv }, copy, new Uint8Array(1)).then((out) => new Uint8Array(out).length),
          subtle.generateKey({ name: 'AES-CBC', length: 128 }, false, ['encrypt']).then((k) => subtle.encrypt({ name: 'AES-CBC', iv }, k, iv)).then((out) => new Uint8Array(out).length),
        ];
        return tasks.reduce((all, task) => all.then((list) => task.then((v) => list + ',' + v)), Promise.resolve(''));
      }).then((list) => console.log('case', 'keys', list + ' extractable=' + false)).catch(report('keys'));
    "#);
    let got = until_logs(&mut env, &mut host, 1, "case ");
    assert_eq!(got, ["case keys ,InvalidAccessError,InvalidAccessError,InvalidAccessError,16,32 extractable=false"]);
    assert_eq!(run(&mut env, &mut host, "console.log('seen', seen.join());"), ["seen "]);
}

#[test]
fn hybrid_kem_keys_survive_cloning() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, r#"
      crypto.subtle.generateKey('MLKEM768-P256', false, ['decapsulateBits'])
        .then((pair) => console.log('case', structuredClone(pair.privateKey).type))
        .catch((e) => console.log('case', e.name, e.message));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case private"]);
}
