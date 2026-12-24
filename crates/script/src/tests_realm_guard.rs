//! A page replaces every global, prototype method, accessor and symbol it can
//! reach. No function of the page may then receive an internal record, the
//! encoded form of a message or a key's bytes, and ordinary results must not
//! change.
use crate::tests::{permission_turn, run, setup, MockEnv};
use crate::ScriptHost;
use std::time::{Duration, Instant};

/// Replaces what a script can replace and lists in `seen` every internal value
/// one of the replacements receives.
const TAMPER: &str = include_str!("testdata/realm_tamper.js");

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

/// Derived, unwrapped and encapsulated secrets stay out of the page's realm
/// unless the page asks for their bytes.
#[test]
fn tampered_realm_derived_and_unwrapped_secrets() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const subtle = crypto.subtle, seven = new Uint8Array(16).fill(7), iv = new Uint8Array(12);
      const hmac = { name: 'HMAC', hash: 'SHA-256' }, data = new Uint8Array([1, 2, 3]);
      const hex = (b) => Array.from(new Uint8Array(b)).join() + ',';
      (async () => {
        const password = await subtle.importKey('raw', seven, 'PBKDF2', false, ['deriveKey', 'deriveBits']);
        const material = await subtle.importKey('raw', seven, 'HKDF', false, ['deriveKey', 'deriveBits']);
        const ec = await subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, false, ['deriveKey', 'deriveBits']);
        const x = await subtle.generateKey('X25519', false, ['deriveKey', 'deriveBits']);
        const kem = await subtle.generateKey('ML-KEM-768', false, ['encapsulateKey', 'decapsulateKey', 'decapsulateBits']);
        const kw = await subtle.generateKey({ name: 'AES-KW', length: 128 }, false, ['wrapKey', 'unwrapKey']);
        const gcm = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['wrapKey', 'unwrapKey']);
        const inner = await subtle.importKey('raw', seven, hmac, true, ['sign']);
        const wrappedRaw = await subtle.wrapKey('raw', inner, kw, 'AES-KW');
        const wrappedJwk = await subtle.wrapKey('jwk', inner, gcm, { name: 'AES-GCM', iv });
        const derivations = [
          [{ name: 'PBKDF2', hash: 'SHA-256', salt: seven, iterations: 2 }, password],
          [{ name: 'HKDF', hash: 'SHA-256', salt: seven, info: data }, material],
          [{ name: 'ECDH', public: ec.publicKey }, ec.privateKey],
          [{ name: 'X25519', public: x.publicKey }, x.privateKey],
        ];
        const secrets = [];
        for (const [algorithm, base] of derivations) secrets.push(hex(await subtle.deriveBits(algorithm, base, 256)));
        const { sharedKey, ciphertext } = await subtle.encapsulateKey('ML-KEM-768', kem.publicKey, hmac, true, ['sign']);
        const decapsulated = hex(await subtle.exportKey('raw', sharedKey));
        secrets.push(decapsulated);
        tamper();
        const keys = [];
        for (const [algorithm, base] of derivations)
          keys.push(await subtle.deriveKey(algorithm, base, { ...hmac, length: 256 }, false, ['sign']));
        keys.push(await subtle.decapsulateKey('ML-KEM-768', kem.privateKey, ciphertext, hmac, false, ['sign']));
        const fresh = await subtle.encapsulateKey('ML-KEM-768', kem.publicKey, hmac, false, ['sign']);
        const unwrapped = [
          await subtle.unwrapKey('raw', wrappedRaw, kw, 'AES-KW', hmac, false, ['sign']),
          await subtle.unwrapKey('jwk', wrappedJwk, gcm, { name: 'AES-GCM', iv }, hmac, false, ['sign']),
        ];
        const during = grabbed.slice(), received = seen.join();
        secrets.push(hex(await subtle.decapsulateBits('ML-KEM-768', kem.privateKey, fresh.ciphertext)));
        let leaked = 0, wrong = 0;
        for (const s of secrets) if (during.includes(s)) leaked++;
        for (const key of unwrapped)
          if (hex(await subtle.sign('HMAC', key, data)) !== hex(await subtle.sign('HMAC', inner, data))) wrong++;
        console.log('case', 'leaked=' + leaked, 'wrong=' + wrong, keys.length + unwrapped.length, 'seen=' + received);
      })().catch((e) => console.log('case', e.name, e.message));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case leaked=0 wrong=0 7 seen="]);
}

/// A clone's usages and extractability are the key's own, whatever the page's
/// methods answer.
#[test]
fn tampered_realm_rsa_ec_and_hkdf_keys() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const subtle = crypto.subtle, clone = structuredClone, seven = new Uint8Array(16).fill(7);
      const name = (p) => p.then(() => 'allowed', (e) => e.name);
      (async () => {
        const rsa = await subtle.generateKey({ name: 'RSA-PSS', modulusLength: 1024, publicExponent: new Uint8Array([1, 0, 1]), hash: 'SHA-256' }, false, ['sign', 'verify']);
        const ec = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
        const hkdf = await subtle.importKey('raw', seven, 'HKDF', false, ['deriveBits']);
        tamper();
        const slice = Array.prototype.slice;
        Array.prototype.slice = function (...args) {
          return typeof this[0] === 'string' ? ['sign', 'verify', 'deriveKey', 'deriveBits'] : slice.apply(this, args);
        };
        const copies = [clone(rsa.privateKey), clone(ec.privateKey), clone(hkdf)];
        const results = [];
        for (const key of copies) results.push(key.algorithm.name, key.extractable, [...key.usages].join('+'));
        results.push(await name(subtle.exportKey('pkcs8', copies[0])), await name(subtle.exportKey('jwk', copies[1])));
        results.push(await name(subtle.deriveKey({ name: 'HKDF', hash: 'SHA-256', salt: seven, info: seven }, copies[2], { name: 'AES-GCM', length: 128 }, false, ['encrypt'])));
        const signature = await subtle.sign({ name: 'RSA-PSS', saltLength: 32 }, copies[0], seven);
        results.push(await subtle.verify({ name: 'RSA-PSS', saltLength: 32 }, rsa.publicKey, signature, seven));
        console.log('case', results.join(), 'seen=' + seen.join());
      })().catch((e) => console.log('case', e.name, e.message));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), [
        "case RSA-PSS,false,sign,ECDSA,false,sign,HKDF,false,deriveBits,InvalidAccessError,InvalidAccessError,InvalidAccessError,true seen="
    ]);
}

#[test]
fn tampered_realm_shared_worker_and_notification() {
    let (mut env, mut host) = setup("<body></body>");
    let worker = format!(r#"{TAMPER}
      tamper();
      onconnect = (c) => {{
        const port = c.ports[0];
        port.onmessage = (e) => port.postMessage([e.data, seen.join()]);
      }};
    "#);
    env.fetches.insert("https://example.test/dir/shared.js".into(), (200, "text/javascript".into(), worker));
    let mut turn = permission_turn();
    turn.decide("notifications", "granted");
    check(&mut env, &mut host, r#"
      const data = sample(), worker = new SharedWorker('shared.js');
      tamper();
      structuredClone = () => 'replaced';
      worker.port.onmessage = (e) => console.log('case', 'shared', e.data[1] === '' ? describe(e.data[0]) : 'worker saw ' + e.data[1]);
      worker.port.postMessage(data);
      console.log('case', 'notification', describe(new Notification('title', { data }).data));
    "#, &["shared", "notification"]);
}

#[test]
fn tampered_realm_service_worker_messages() {
    let (mut env, mut host) = setup("<body></body>");
    let worker = format!(r#"{TAMPER}
      tamper();
      onactivate = (e) => e.waitUntil(clients.claim());
      onmessage = (e) => e.source.postMessage([e.data, seen.join()]);
    "#);
    env.fetches.insert("https://example.test/dir/sw.js".into(), (200, "text/javascript".into(), worker));
    check(&mut env, &mut host, r#"
      const data = sample();
      navigator.serviceWorker.onmessage = (e) => console.log('case', 'reply', e.data[1] === '' ? describe(e.data[0]) : 'worker saw ' + e.data[1]);
      navigator.serviceWorker.register('sw.js').then((r) => {
        tamper();
        r.installing.postMessage(data);
      });
    "#, &["reply"]);
}

#[test]
fn tampered_realm_stored_records() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const open = indexedDB.open('records', 1);
      open.onupgradeneeded = () => {
        const store = open.result.createObjectStore('s');
        store.createIndex('i', 'n');
        store.put({ n: 1, text: 'MARKER' }, 1);
      };
      open.onsuccess = () => {
        tamper();
        const store = open.result.transaction('s').objectStore('s');
        const all = store.getAll(), indexed = store.index('i').getAll();
        indexed.onsuccess = () => console.log('case', all.result[0].text, indexed.result[0].text, 'seen=' + seen.join());
      };
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case MARKER MARKER seen="]);
}

/// Where crypto is not exposed the codec has no key support: a page property
/// of that name is not consulted.
#[test]
fn tampered_realm_codec_has_no_prototype() {
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute("http://example.test/dir/page.html").unwrap();
    let mut host = ScriptHost::new(&mut env);
    run(&mut env, &mut host, TAMPER);
    let out = run(&mut env, &mut host, r#"
      tamper();
      const copy = structuredClone(sample());
      console.log(describe(copy), 'seen=' + seen.join());
    "#);
    assert_eq!(out, [format!("{DESCRIBED} seen=")]);
}

#[test]
fn unserializable_objects_throw_data_clone_error() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
      const values = [Promise.resolve(1), new WeakMap(), new WeakSet(), new Response('x'), new Request('x'), [1][Symbol.iterator](), Object(Symbol())];
      console.log(values.map((v) => { try { structuredClone(v); return 'cloned'; } catch (e) { return e.name; } }).join());
      console.log(structuredClone({ a: [new DOMPoint(1, 2)] }).a[0].x);
    "#);
    assert_eq!(out, [["DataCloneError"; 7].join(","), "1".to_string()]);
}

#[test]
fn quota_exceeded_errors_keep_their_quota_when_cloned() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
      for (const options of [{ quota: 0.1, requested: 1 }, {}]) {
        const copy = structuredClone(new QuotaExceededError('full', options));
        console.log(copy instanceof QuotaExceededError, copy.name, copy.message, copy.quota, copy.requested);
      }
    "#);
    assert_eq!(out, ["true QuotaExceededError full 0.1 1", "true QuotaExceededError full null null"]);
}

/// A message that cannot be encoded leaves a transferred stream where it was.
#[test]
fn a_failed_clone_leaves_streams_unlocked() {
    let (mut env, mut host) = setup("<body></body>");
    let out = run(&mut env, &mut host, r#"
      const results = [];
      let refused = false;
      // A graph this deep fails in one of two places. Encoding the record runs
      // out of native stack first, at a depth that depends on the thread's
      // stack (4000 and 8000 on a test thread); 16000 is past the realm's
      // fixed limit of nested calls, so it is refused whatever the stack.
      for (const depth of [4000, 8000, 16000]) {
        let deep = [];
        for (let i = 0; i < depth; i++) deep = [deep];
        const stream = new ReadableStream();
        try { structuredClone({ deep, stream }, { transfer: [stream] }); }
        catch (e) {
          if (depth === 16000) refused = true;
          if (stream.locked) results.push(depth + ' ' + e.name + ' locked');
        }
      }
      console.log('left locked:', results.join(), 'deepest refused:', refused);
    "#);
    assert_eq!(out, ["left locked:  deepest refused: true"]);
}

/// Cache.put gives up on a body as soon as it is larger than the cache budget.
#[test]
fn cache_put_stops_reading_at_the_storage_budget() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = ScriptHost::new(&mut env);
    // A body that never ends: past 64 MiB the server only holds the connection.
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = Vec::new();
        while line != b"\r\n" {
            line.clear();
            if reader.read_until(b'\n', &mut line).unwrap_or(0) == 0 { return; }
        }
        let chunk = [b'x'; 65536];
        let mut written = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n");
        for _ in 0..1024 {
            if written.is_err() { return; }
            written = socket.write_all(&chunk);
        }
        std::thread::sleep(Duration::from_secs(30));
    });
    run(&mut env, &mut host, r#"
      (async () => {
        const cache = await caches.open('budget');
        await cache.put('/endless', await fetch('/endless'));
        console.log('case stored');
      })().catch((e) => console.log('case', e.name));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case QuotaExceededError"]);
}

/// A cloned key's algorithm does not pass through the page's accessors.
#[test]
fn tampered_realm_cloned_key_algorithms() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const subtle = crypto.subtle, clone = structuredClone;
      (async () => {
        const hmac = await subtle.generateKey({ name: 'HMAC', hash: 'SHA-256', length: 256 }, false, ['sign']);
        const ec = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
        const aes = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['encrypt']);
        tamper();
        // Accessors that would change whatever is assigned through them.
        for (const [member, other] of [['name', 'ECDSA'], ['namedCurve', 'P-521'], ['hash', { name: 'SHA-1' }], ['length', 1]])
          Object.defineProperty(Object.prototype, member, { configurable: true, get() { return other; }, set() {
            Object.defineProperty(this, member, { value: other, writable: true, enumerable: true, configurable: true }); } });
        const results = [];
        for (const key of [hmac, ec.privateKey, ec.publicKey, aes]) {
          const a = clone(key).algorithm;
          const own = (o, member) => Object.getOwnPropertyDescriptor(o, member)?.value;
          const hash = own(a, 'hash');
          results.push([own(a, 'name'), hash && own(hash, 'name'), own(a, 'namedCurve'), own(a, 'length')].join(' '));
        }
        console.log('case', results.join());
      })().catch((e) => console.log('case', e.name, e.message));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case HMAC SHA-256  256,ECDSA  P-256 ,ECDSA  P-256 ,AES-GCM   128"]);
}

/// KMAC verification does not hand the page the MAC it compares with.
#[test]
fn tampered_realm_kmac_verification() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, TAMPER);
    run(&mut env, &mut host, r#"
      const subtle = crypto.subtle, data = new Uint8Array([1, 2, 3]), algorithm = { name: 'KMAC256', outputLength: 256 };
      (async () => {
        const key = await subtle.generateKey({ name: 'KMAC256' }, false, ['sign', 'verify']);
        const mac = new Uint8Array(await subtle.sign(algorithm, key, data));
        const expected = Array.from(mac).join() + ',';
        tamper();
        const forged = new Uint8Array(32);
        const results = [await subtle.verify(algorithm, key, forged, data), await subtle.verify(algorithm, key, new Uint8Array(31), data)];
        const leaked = grabbed.includes(expected);
        results.push(await subtle.verify(algorithm, key, mac, data));
        console.log('case', results.join(), 'leaked=' + leaked);
      })().catch((e) => console.log('case', e.name, e.message));
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 1, "case "), ["case false,false,true leaked=false"]);
}

/// Record and index lists are changed in place: an aborted transaction leaves
/// no trace, and a cursor over an index may delete as it goes.
#[test]
fn indexed_db_abort_and_deleting_index_cursors() {
    let (mut env, mut host) = setup("<body></body>");
    run(&mut env, &mut host, r#"
      const open = indexedDB.open('walk', 1);
      open.onupgradeneeded = () => open.result.createObjectStore('s').createIndex('i', 'n');
      open.onsuccess = () => {
        const db = open.result;
        const done = (t) => new Promise((ok) => { t.oncomplete = () => ok('complete'); t.onabort = () => ok('abort'); });
        const store = () => { const t = db.transaction('s', 'readwrite'); return [t, t.objectStore('s')]; };
        const fill = () => {
          const [t, s] = store();
          s.clear();
          [3, 1, 2, 1, 3, 2].forEach((n, i) => s.put({ n }, i + 1));
          return done(t);
        };
        const state = () => new Promise((ok) => {
          const [t, s] = store();
          const keys = s.getAllKeys(), values = s.getAll(), indexed = s.index('i').getAllKeys();
          t.oncomplete = () => ok(keys.result.join('') + '/' + values.result.map((v) => v.n).join('') + '/' + indexed.result.join(''));
        });
        (async () => {
          await fill();
          const [t, s] = store();
          s.delete(IDBKeyRange.bound(2, 3));
          s.put({ n: 9 }, 1);
          s.delete(6);
          s.index('i').openCursor().onsuccess = (e) => { const c = e.target.result; if (c) { c.delete(); c.continue(); } };
          const count = s.count();
          count.onsuccess = () => t.abort();
          console.log('case', 'abort', await done(t), await state());
          for (const direction of ['next', 'prev', 'nextunique', 'prevunique']) {
            await fill();
            const [t, s] = store(), seen = [];
            s.index('i').openCursor(null, direction).onsuccess = (e) => {
              const c = e.target.result;
              if (c) { seen.push(c.primaryKey); c.delete(); c.continue(); }
            };
            await done(t);
            console.log('case', direction, seen.join(''), await state());
          }
        })().catch((e) => console.log('case', e.name, e.message));
      };
    "#);
    assert_eq!(until_logs(&mut env, &mut host, 5, "case "), [
        "case abort abort 123456/312132/243615",
        "case next 243615 //",
        "case prev 516342 //",
        "case nextunique 231 456/132/465",
        "case prevunique 132 456/132/465",
    ]);
}
