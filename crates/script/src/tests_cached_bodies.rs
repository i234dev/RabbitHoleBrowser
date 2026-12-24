//! What Cache.put and respondWith take from a Response is the whole body the
//! page would read, however the body arrives and whichever side of a clone is
//! stored. The responses come from a loopback server, piece by piece.
use crate::tests::{run, MockEnv};
use crate::ScriptHost;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const LARGE: usize = 300_000;

/// `/held?counted` connections the browser has closed.
static CLOSED: AtomicUsize = AtomicUsize::new(0);

fn answer(mut socket: TcpStream) {
    let mut reader = BufReader::new(socket.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 { return; }
    let (mut line, mut length) = (String::new(), 0);
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") { length = n.trim().parse().unwrap(); }
        line.clear();
    }
    let mut sent = vec![0; length];
    reader.read_exact(&mut sent).unwrap();
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let head = "Access-Control-Allow-Origin: *\r\nContent-Type: text/plain\r\nConnection: close\r\n";
    let chunk = |data: &str| format!("{:x}\r\n{data}\r\n", data.len());
    let _ = match path.split('?').next().unwrap() {
        "/slow" => (|| {
            write!(socket, "HTTP/1.1 200 OK\r\n{head}Transfer-Encoding: chunked\r\n\r\n")?;
            for part in ["one,", "two,", "three"] {
                std::thread::sleep(Duration::from_millis(40));
                socket.write_all(chunk(part).as_bytes())?;
            }
            socket.write_all(b"0\r\n\r\n")
        })(),
        "/large" => (|| {
            write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: {LARGE}\r\n\r\n")?;
            for part in "0123456789".repeat(LARGE / 10).as_bytes().chunks(50_000) {
                socket.write_all(part)?;
                std::thread::sleep(Duration::from_millis(3));
            }
            Ok(())
        })(),
        // Never ends: waits for the browser to close the connection.
        "/held" => (|| {
            write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: 1000000\r\n\r\n{}", "x".repeat(100_000))?;
            let _ = socket.read(&mut [0]);
            if path.ends_with("?counted") { CLOSED.fetch_add(1, Ordering::SeqCst); }
            Ok(())
        })(),
        "/events" => (|| {
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: one\n\ndata: two\n\n")?;
            let _ = socket.read(&mut [0]);
            Ok(())
        })(),
        "/echo" => write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: {length}\r\n\r\n{}", String::from_utf8(sent).unwrap()),
        // Fewer bytes than announced.
        "/broken" => write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: 100\r\n\r\npartial"),
        "/empty" => write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: 0\r\n\r\n"),
        "/none" => write!(socket, "HTTP/1.1 204 No Content\r\n{head}\r\n"),
        _ => write!(socket, "HTTP/1.1 200 OK\r\n{head}Content-Length: 5\r\n\r\nplain"),
    };
}

/// A server on its own origin. Every connection has its own thread.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() { std::thread::spawn(move || answer(socket)); }
    });
    origin
}

/// Runs `cases`, a list of `[name, async function]`, in a page and returns
/// one line per case.
fn outcomes(cases: &str) -> Vec<String> {
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("{}/", serve())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = ScriptHost::new(&mut env);
    run(&mut env, &mut host, &format!("var OTHER = '{}';", serve()));
    run(&mut env, &mut host, r#"
      var cache, finished = false;
      const stored = async (key) => {
        const hit = await cache.match(key);
        if (!hit) return 'nothing';
        const text = await hit.text();
        return text.length > 100 ? text.length + (/^(0123456789)+$/.test(text) ? ' whole' : ' damaged') : '"' + text + '"';
      };
      const rejected = (promise) => promise.then(() => 'stored', (e) => e.name);
    "#);
    run(&mut env, &mut host, &format!(r#"
      (async () => {{
        cache = await caches.open('bodies');
        for (const [name, test] of [{cases}]) console.log(name + ':', await test().catch((e) => 'threw ' + e));
        finished = true;
        console.log('finished');
      }})();
    "#));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        env.now += 1.0;
        let now = env.now;
        host.run_timers(&mut env, now);
        host.run_jobs(&mut env);
        let logs: Vec<String> = env.logs.iter().filter(|(level, _)| level == "log").map(|(_, text)| text.clone()).collect();
        if logs.last().is_some_and(|l| l == "finished") { return logs[..logs.len() - 1].to_vec(); }
        assert!(Instant::now() < deadline, "unfinished: {:?}", env.logs);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn cache_put_stores_the_body_of_either_side_of_a_clone() {
    assert_eq!(outcomes(r#"
      ['clone, original read', async () => {
        const r = await fetch('/slow'), put = cache.put('/a', r.clone()), text = await r.text();
        await put;
        return text + ' ' + await stored('/a');
      }],
      ['original, clone read', async () => {
        const r = await fetch('/slow'), copy = r.clone(), put = cache.put('/b', r), text = await copy.text();
        await put;
        return text + ' ' + await stored('/b');
      }],
      ['clone read first', async () => {
        const r = await fetch('/slow'), copy = r.clone(), text = await copy.text();
        await cache.put('/c', r);
        return text + ' ' + await stored('/c');
      }],
      ['original read first', async () => {
        const r = await fetch('/slow'), copy = r.clone(), text = await r.text();
        await cache.put('/d', copy);
        return text + ' ' + await stored('/d');
      }],
      ['clone of a clone', async () => {
        const r = await fetch('/slow'), second = r.clone().clone(), third = r.clone();
        await Promise.all([cache.put('/e', second), cache.put('/f', third)]);
        return await r.text() + ' ' + await stored('/e') + ' ' + await stored('/f');
      }],
      ['nobody reads the original', async () => {
        const r = await fetch('/slow');
        await cache.put('/g', r.clone());
        return r.bodyUsed + ' ' + await stored('/g');
      }],
      ['stream exposed before', async () => {
        const r = await fetch('/slow'), before = r.body, copy = r.clone();
        await cache.put('/h', copy);
        return before.locked + ' ' + (r.body !== before) + ' ' + await r.text() + ' ' + await stored('/h');
      }],
      ['large', async () => {
        const r = await fetch('/large'), put = cache.put('/i', r.clone()), text = await r.text();
        await put;
        return text.length + ' ' + await stored('/i');
      }],
      ['other origin', async () => {
        const r = await fetch(OTHER + '/slow'), put = cache.put(OTHER + '/slow', r.clone()), text = await r.text();
        await put;
        const hit = await cache.match(OTHER + '/slow');
        return text + ' ' + hit.type + ' ' + (hit.url === OTHER + '/slow') + ' ' + await stored(OTHER + '/slow');
      }],
      ['clones of a match', async () => {
        const hit = await cache.match('/a');
        return (await Promise.all([hit.clone().text(), hit.clone().text(), hit.text()])).join(' ');
      }],
    "#), [
        "clone, original read: one,two,three \"one,two,three\"",
        "original, clone read: one,two,three \"one,two,three\"",
        "clone read first: one,two,three \"one,two,three\"",
        "original read first: one,two,three \"one,two,three\"",
        "clone of a clone: one,two,three \"one,two,three\" \"one,two,three\"",
        "nobody reads the original: false \"one,two,three\"",
        "stream exposed before: true true one,two,three \"one,two,three\"",
        "large: 300000 300000 whole",
        "other origin: one,two,three cors true \"one,two,three\"",
        "clones of a match: one,two,three one,two,three one,two,three",
    ]);
}

#[test]
fn cache_put_stores_nothing_when_the_body_is_not_whole() {
    assert_eq!(outcomes(r#"
      ['partly read', async () => {
        const r = await fetch('/slow'), reader = r.body.getReader();
        await reader.read();
        reader.releaseLock();
        return await rejected(cache.put('/a', r)) + ' ' + await stored('/a');
      }],
      ['locked', async () => {
        const r = await fetch('/slow');
        r.body.getReader();
        return await rejected(cache.put('/b', r)) + ' ' + await stored('/b');
      }],
      ['stream taken before', async () => {
        const r = await fetch('/slow'), body = r.body, put = cache.put('/c', r);
        let taken = 'free';
        await Promise.resolve();
        await Promise.resolve();
        try { body.getReader(); } catch (e) { taken = e.name; }
        await put;
        return taken + ' ' + await stored('/c');
      }],
      ['broken', async () => await rejected(fetch('/broken').then(r => cache.put('/d', r))) + ' ' + await stored('/d')],
      ['broken clone', async () => {
        const result = await rejected(fetch('/broken').then(r => { const put = cache.put('/e', r.clone()); r.text().catch(() => {}); return put; }));
        return result + ' ' + await stored('/e');
      }],
      ['aborted', async () => {
        const abort = new AbortController(), r = await fetch('/slow', { signal: abort.signal }), put = rejected(cache.put('/f', r.clone()));
        abort.abort();
        return await put + ' ' + await stored('/f');
      }],
      ['cloned after the abort', async () => {
        const abort = new AbortController(), r = await fetch('/slow', { signal: abort.signal });
        abort.abort();
        const result = await rejected(Promise.resolve().then(() => cache.put('/g', r.clone())));
        return (result !== 'stored') + ' ' + await stored('/g');
      }],
    "#), [
        "partly read: TypeError nothing",
        "locked: TypeError nothing",
        "stream taken before: TypeError \"one,two,three\"",
        "broken: TypeError nothing",
        "broken clone: TypeError nothing",
        "aborted: AbortError nothing",
        "cloned after the abort: true nothing",
    ]);
}

#[test]
fn cache_put_keeps_bodies_that_are_empty_opaque_or_made_by_the_page() {
    assert_eq!(outcomes(r#"
      ['empty', async () => {
        const r = await fetch('/empty');
        await cache.put('/a', r.clone());
        await cache.put('/b', r);
        return await stored('/a') + ' ' + await stored('/b');
      }],
      ['no content', async () => {
        await cache.put('/c', (await fetch('/none')).clone());
        return (await cache.match('/c')).status + ' ' + await stored('/c');
      }],
      ['opaque', async () => {
        const r = await fetch(OTHER + '/slow', { mode: 'no-cors' });
        await cache.put('/d', r.clone());
        const hit = await cache.match('/d');
        return hit.type + ' ' + hit.status + ' ' + await stored('/d');
      }],
      ['text', async () => {
        const r = new Response('made');
        await cache.put('/e', r.clone());
        return await stored('/e') + ' ' + await r.text();
      }],
      ['stream', async () => {
        const r = new Response(new ReadableStream({ start(c) { c.enqueue(new Uint8Array([104, 105])); c.close(); } })), copy = r.clone();
        await cache.put('/f', copy);
        await cache.put('/g', r);
        return await stored('/f') + ' ' + await stored('/g');
      }],
      ['wrapped', async () => {
        const r = await fetch('/slow');
        await cache.put('/h', new Response(r.clone().body, r));
        return await stored('/h') + ' ' + await r.text();
      }],
      ['add', async () => { await cache.add('/slow?1'); return stored('/slow?1'); }],
      ['addAll', async () => { await cache.addAll(['/slow?2', '/large?2']); return await stored('/slow?2') + ' ' + await stored('/large?2'); }],
    "#), [
        "empty: \"\" \"\"",
        "no content: 204 \"\"",
        "opaque: opaque 0 \"\"",
        "text: \"made\" made",
        "stream: \"hi\" \"hi\"",
        "wrapped: \"one,two,three\" one,two,three",
        "add: \"one,two,three\"",
        "addAll: \"one,two,three\" 300000 whole",
    ]);
}

#[test]
fn clones_of_a_large_body_are_whole_and_one_may_stay_unread() {
    assert_eq!(outcomes(r#"
      ['many', async () => {
        const r = await fetch('/large'), clones = Array.from({ length: 20 }, () => r.clone()), idle = r.clone();
        const lengths = await Promise.all([r, ...clones].map(async (c) => (await c.text()).length));
        await cache.put('/a', idle);
        return lengths.length + ' ' + new Set(lengths).size + ' ' + lengths[0] + ' ' + await stored('/a');
      }],
      ['stream over the cache budget', async () => {
        let cancelled = false;
        const endless = new ReadableStream({ pull(c) { c.enqueue(new Uint8Array(1 << 20)); }, cancel() { cancelled = true; } });
        return await rejected(cache.put('/b', new Response(endless))) + ' ' + cancelled + ' ' + await stored('/b');
      }],
      ['request clones', async () => {
        const make = () => new Request('/echo', { method: 'POST', body: 'sent' });
        const first = make(), copy = first.clone(), again = new Request(make().clone());
        const read = make();
        read.body;
        const all = [fetch(copy), fetch(first), fetch(again), fetch(new Request(read)), fetch(make().clone())];
        return (await Promise.all(all.map(async (r) => (await r).text()))).join(' ');
      }],
    "#), [
        "many: 21 1 300000 300000 whole",
        "stream over the cache budget: QuotaExceededError true nothing",
        "request clones: sent sent sent sent sent",
    ]);
}

/// The connection lasts as long as one side of the response can still read it.
#[test]
fn collected_clones_release_the_body() {
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("{}/", serve())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let mut host = ScriptHost::new(&mut env);
    run(&mut env, &mut host, r#"
      var state = 'waiting';
      (async () => {
        const r = await fetch('/held?counted');
        globalThis.kept = r.clone();
        for (let i = 0; i < 20; i++) r.clone();
        const reader = r.body.getReader();
        await reader.read();
        reader.releaseLock();
        state = 'read';
      })();
    "#);
    let deadline = Instant::now() + Duration::from_secs(20);
    let turn = |env: &mut MockEnv, host: &mut ScriptHost| {
        env.now += 1.0;
        let now = env.now;
        host.run_timers(env, now);
        host.run_jobs(env);
        std::thread::sleep(Duration::from_millis(5));
        assert!(Instant::now() < deadline, "{:?}", env.logs);
    };
    while run(&mut env, &mut host, "console.log(state);") != ["read"] { turn(&mut env, &mut host); }
    for _ in 0..20 { host.gc(); turn(&mut env, &mut host); }
    assert_eq!(CLOSED.load(Ordering::SeqCst), 0, "one clone is still reachable");
    run(&mut env, &mut host, "delete globalThis.kept;");
    while CLOSED.load(Ordering::SeqCst) == 0 { host.gc(); turn(&mut env, &mut host); }
}

/// Whatever a turn delivers, its temporary roots end with it: a page that
/// lives long must not keep every message, response and event it ever got.
#[test]
fn deliveries_leave_no_roots_behind() {
    let mut env = MockEnv::new("<body></body>");
    env.url = rabbithole_net::Url::parse_absolute(&format!("{}/", serve())).unwrap();
    env.net = Some(rabbithole_net::Fetcher::isolated());
    let worker = env.url.join("/worker.js").unwrap().to_string();
    env.fetches.insert(worker, (200, "text/javascript".into(), "postMessage('up'); onmessage = e => postMessage(e.data);".into()));
    let mut host = ScriptHost::new(&mut env);
    let mut left = Vec::new();
    for (name, script) in [
        ("fetch", "fetch('/plain').then(r => r.text()).then(done)"),
        ("failed fetch", "fetch('http://127.0.0.1:1/').catch(done)"),
        ("aborted fetch", "{ const a = new AbortController(); fetch('/held', { signal: a.signal }).then(r => { a.abort(); return r.text(); }).catch(done); }"),
        ("xhr", "{ const x = new XMLHttpRequest(); x.open('GET', '/plain'); x.responseType = 'arraybuffer'; x.onloadend = done; x.send(); }"),
        ("xhr upload", "{ const x = new XMLHttpRequest(); x.open('POST', '/echo'); x.upload.onprogress = () => {}; x.onloadend = done; x.send('sent'); }"),
        ("event source", "{ const s = new EventSource('/events'); s.onmessage = e => { if (e.data === 'two') { s.close(); done(); } }; }"),
        ("timer", "{ let n = 0; const t = setInterval(() => { if (++n === 5) { clearInterval(t); done(); } }, 1); }"),
        ("ports", "{ const c = new MessageChannel(); c.port2.onmessage = done; c.port1.postMessage({ a: [1] }); }"),
        ("window message", "onmessage = done; postMessage({ a: 1 }, '*')"),
        ("broadcast", "{ const a = new BroadcastChannel('b'), b = new BroadcastChannel('b'); b.onmessage = () => { a.close(); b.close(); done(); }; a.postMessage({ a: 1 }); }"),
        ("worker", "{ const w = new Worker('/worker.js'); let n = 0; w.onmessage = () => { if (++n === 1) w.postMessage({ a: 1 }); else { w.terminate(); done(); } }; }"),
        ("mutation observer", "new MutationObserver(done).observe(document.body, { attributes: true }); document.body.setAttribute('a', '1')"),
        ("indexed db", "{ const q = indexedDB.open('d', 1); q.onupgradeneeded = () => q.result.createObjectStore('s').put({ a: 1 }, 1); q.onsuccess = () => { const g = q.result.transaction('s').objectStore('s').get(1); g.onsuccess = done; }; }"),
        ("cache", "caches.open('c').then(c => c.put('/x', new Response('x')).then(() => c.match('/x'))).then(done)"),
        ("blob", "{ const f = new FileReader(); f.onload = done; f.readAsText(new Blob(['x'])); }"),
        ("animation frame", "requestAnimationFrame(done)"),
        ("idle callback", "requestIdleCallback(done)"),
    ] {
        let before = host.realm().native_roots.len();
        run(&mut env, &mut host, &format!("var finished = false; var done = () => {{ finished = true; }}; {script};"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while run(&mut env, &mut host, "console.log(finished);") != ["true"] {
            if Instant::now() > deadline {
                left.push(format!("{name} never arrived"));
                break;
            }
            env.now += 16.0;
            let now = env.now;
            host.run_timers(&mut env, now);
            host.run_jobs(&mut env);
            std::thread::sleep(Duration::from_millis(1));
        }
        let after = host.realm().native_roots.len();
        if after != before { left.push(format!("{name} {}", after - before)); }
    }
    assert!(left.is_empty(), "roots left: {left:?}\n{:?}", env.errors());
}
