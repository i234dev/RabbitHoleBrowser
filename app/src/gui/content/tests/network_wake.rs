//! The network wakes a page that waits for it: a page whose request or
//! connection stays silent does not run at all, and a result that arrives is
//! delivered with nothing else to wake the page.
use super::*;
use rabbithole_engine::net::websocket::{accept_key, read_frame};
use std::io::{BufRead, BufReader};
use std::net::TcpStream;

/// A server for one test. `/hang...` never answers; `/later/<us>` answers "ok"
/// after that many microseconds; `/burst/<n>` is a WebSocket that sends the
/// numbers below n and the word "end"; `/echo` one that answers each message;
/// `/sse/<n>` an event stream of n events; `/chunks/<n>` a body in n pieces.
/// Any other path is the page.
fn server(html: impl Into<String>) -> String {
    let html = html.into();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            let html = html.clone();
            std::thread::spawn(move || answer(stream, &html));
        }
    });
    origin
}

fn answer(mut out: TcpStream, html: &str) -> Option<()> {
    let _ = out.set_nodelay(true);
    let mut reader = BufReader::new(out.try_clone().ok()?);
    loop {
        let (mut path, mut key) = (String::new(), None);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim();
            if line.is_empty() {
                break;
            }
            if path.is_empty() {
                path = line.split(' ').nth(1)?.to_string();
            }
            if line.to_ascii_lowercase().starts_with("sec-websocket-key:") {
                key = Some(line[18..].trim().to_string());
            }
        }
        let number = path.rsplit('/').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
        if let Some(key) = key {
            write!(out, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(&key)).ok()?;
            for i in 0..number {
                text_frame(&mut out, &i.to_string())?;
            }
            if number > 0 {
                text_frame(&mut out, "end")?;
            }
            while let Ok(frame) = read_frame(&mut reader, 1 << 16) {
                text_frame(&mut out, std::str::from_utf8(&frame.payload).ok()?)?;
            }
            return None;
        }
        if path.starts_with("/hang") {
            let _ = reader.read(&mut [0; 1]);
            return None;
        }
        if path.starts_with("/sse") {
            write!(out, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\n").ok()?;
            for i in 0..number {
                std::thread::sleep(Duration::from_micros(i * 379 % 9000));
                write!(out, "data: {i}\n\n").ok()?;
            }
            let _ = reader.read(&mut [0; 1]);
            return None;
        }
        if path.starts_with("/chunks") {
            write!(out, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nTransfer-Encoding: chunked\r\n\r\n").ok()?;
            for i in 0..number {
                std::thread::sleep(Duration::from_micros(i * 211 % 3000));
                write!(out, "4\r\nabcd\r\n").ok()?;
            }
            write!(out, "0\r\n\r\n").ok()?;
            continue;
        }
        let (kind, body) = if path.starts_with("/later") {
            std::thread::sleep(Duration::from_micros(number));
            ("text/plain", "ok")
        } else if path.starts_with("/pic") {
            std::thread::sleep(Duration::from_micros(number));
            ("image/svg+xml", "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'/>")
        } else if path.starts_with("/frame") {
            std::thread::sleep(Duration::from_micros(number));
            ("text/html", "<!doctype html>f")
        } else {
            ("text/html", html)
        };
        write!(out, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nCache-Control: no-store\r\nContent-Length: {}\r\n\r\n{body}", body.len()).ok()?;
    }
}

fn text_frame(out: &mut TcpStream, text: &str) -> Option<()> {
    let mut frame = vec![0x81];
    if text.len() < 126 { frame.push(text.len() as u8) } else { frame.push(126); frame.extend((text.len() as u16).to_be_bytes()) }
    frame.extend(text.as_bytes());
    out.write_all(&frame).ok()
}

/// (With an icon of its own, so that nothing asks for `/favicon.ico`.)
fn page(script: &str) -> String {
    format!("<!doctype html><link rel=icon href='data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA='><body><script>{script}</script>")
}

fn open(tab: u64, sink: &Sink, html: &str) -> ContentHandle {
    let h = spawn(tab, sink);
    h.send(ToContent::Navigate { request: Request::get(url(&format!("{}/page", server(html)))), push_history: true });
    h
}

/// Wait for a console line without asking the page anything: a question would
/// wake it.
fn line(rx: &Received, tab: u64, start: &str, limit: Duration) -> Option<String> {
    let mut found = None;
    wait_for(rx, tab, limit, |m| {
        if let FromContent::Console(lines) = m {
            found = lines.iter().find(|(_, text)| text.starts_with(start)).map(|(_, text)| text.clone());
        }
        found.is_some()
    });
    found
}

fn turns(tab: u64) -> u64 {
    super::super::worker::TEST_LOOP_TURNS.lock().unwrap().iter().find(|e| e.0 == tab).map(|e| e.1).unwrap_or(0)
}

const LIMIT: Duration = Duration::from_secs(60);

#[test]
fn a_page_whose_network_is_silent_does_not_run() {
    let ready = "console.log('ready')";
    let cases = [
        ("nothing", page(ready)),
        ("a WebSocket", page(&format!("const s=new WebSocket('ws://'+location.host+'/quiet');s.onopen=()=>{ready}"))),
        ("an EventSource", page(&format!("const s=new EventSource('/sse/0');s.onopen=()=>{ready}"))),
        ("a fetch", page(&format!("fetch('/hang').catch(()=>0);{ready}"))),
        ("an XMLHttpRequest", page(&format!("const x=new XMLHttpRequest;x.open('GET','/hang');x.timeout=600000;x.send();{ready}"))),
        ("a body", page(&format!("fetch('/sse/0').then(r=>{{r.text();{ready}}})"))),
        ("a script", page(&format!("const s=document.createElement('script');s.src='/hang.js';document.head.append(s);{ready}"))),
        ("a picture", format!("{}<img src='/hang.png' width=20 height=20>", page(ready))),
        ("an icon", format!("<!doctype html><link rel=icon href='/hang.ico'><script>{ready}</script>")),
        ("a frame", format!("{}<iframe src='/hang.html'></iframe>", page(ready))),
        ("a stylesheet", page(&format!("onload=()=>setTimeout(()=>{{const l=document.createElement('link');l.rel='stylesheet';l.href='/hang.css';document.head.append(l);{ready}}})"))),
        ("a font", page(&format!("onload=()=>setTimeout(()=>{{const f=new FontFace('Slow','url(/hang.woff2)');document.fonts.add(f);f.load().catch(()=>0);document.fonts.ready.then(()=>0);{ready}}})"))),
        ("a worker's fetch", page("const w=new Worker(URL.createObjectURL(new Blob([`fetch('${location.origin}/hang').catch(()=>0);postMessage(1)`])));w.onmessage=()=>console.log('ready')")),
        ("a worker's WebSocket", page("const w=new Worker(URL.createObjectURL(new Blob([`const s=new WebSocket('ws://${location.host}/quiet');s.onopen=()=>postMessage(1)`])));w.onmessage=()=>console.log('ready')")),
    ];
    let (sink, rx) = sink();
    let mut tabs = Vec::new();
    for (name, html) in &cases {
        for shown in [true, false] {
            let tab = unique_tab();
            let opened = std::time::Instant::now();
            let h = open(tab, &sink, html);
            line(&rx, tab, "ready", LIMIT).unwrap_or_else(|| panic!("{name}: the page did not start"));
            h.send(ToContent::SetActive(shown));
            tabs.push((name, shown, tab, h, opened));
        }
    }
    // Each page is watched from second 6 to second 10 of its own: the
    // collector's work and the settling of the page end first, and at second 15
    // the network gives up the request, which wakes the page once. (A loaded
    // machine takes seconds to open them all.)
    let mut looks: Vec<_> = tabs.iter().enumerate()
        .flat_map(|(i, t)| [6, 10].map(|at| (t.4 + Duration::from_secs(at), i))).collect();
    looks.sort();
    let mut before = vec![None; tabs.len()];
    let mut busy = Vec::new();
    for (at, i) in looks {
        std::thread::sleep(at.saturating_duration_since(std::time::Instant::now()));
        let (name, shown, tab, ..) = &tabs[i];
        let now = (turns(*tab), std::time::Instant::now());
        let Some((n, since)) = before[i].replace(now) else { continue };
        if now.0 - n > 4 {
            busy.push(format!("{name} ({}): {} turns in {:?}", if *shown { "shown" } else { "hidden" }, now.0 - n, now.1 - since));
        }
    }
    assert!(busy.is_empty(), "{busy:#?}");
}

/// One result at a time, each at another moment of the page's turn. Nothing
/// else would ever wake the page: a lost wakeup ends the count.
#[test]
fn no_result_is_left_waiting() {
    let rounds = 400;
    let cases = [
        ("fetch", format!("for(let i=0;i<{rounds};i++)await (await fetch('/later/'+i*977%23000)).text();")),
        ("xhr", format!("for(let i=0;i<{rounds};i++)await new Promise(r=>{{const x=new XMLHttpRequest;x.onloadend=r;x.open('GET','/later/'+i*977%23000);x.send()}});")),
        ("body", "for(let i=0;i<8;i++){const t=await (await fetch('/chunks/200')).text();if(t.length!==800)throw t.length}".into()),
        ("clone", "for(let i=0;i<8;i++){const r=await fetch('/chunks/100'),c=r.clone();const [a,b]=await Promise.all([r.text(),c.text()]);if(a.length!==400||a!==b)throw a.length}".into()),
        ("ws", format!("const s=new WebSocket('ws://'+location.host+'/echo');await new Promise(r=>s.onopen=r);const t=performance.now();for(let i=0;i<{}&&(i<200||performance.now()-t<60000);i++){{await new Promise(r=>{{s.onmessage=e=>{{if(e.data!=i)throw e.data;r()}};s.send(i)}});if(i%10==9)console.log('on '+(i+1))}}", rounds * 4)),
        ("sse", format!("await new Promise((r,x)=>{{let n=0;const s=new EventSource('/sse/{rounds}');s.onmessage=e=>{{if(e.data!=n++)x(e.data);if(n==={rounds})r()}}}});")),
        ("picture", format!("for(let i=0;i<{};i++)await new Promise((r,x)=>{{const m=new Image;m.onload=r;m.onerror=()=>x('picture '+i);m.src='/pic'+i+'/'+i*977%23000}});", rounds / 4)),
        ("script", format!("for(let i=0;i<{};i++)await new Promise(r=>{{const s=document.createElement('script');s.onload=s.onerror=r;s.src='/later/'+(i*977%23000)+'?'+i;document.head.append(s)}});", rounds / 4)),
        ("frame", format!("for(let i=0;i<{};i++)await new Promise(r=>{{const f=document.createElement('iframe');f.onload=()=>{{f.remove();r()}};f.src='/frame/'+i*977%23000;document.body.append(f)}});", rounds / 8)),
        ("worker", format!("const w=new Worker(URL.createObjectURL(new Blob([`(async()=>{{for(let i=0;i<{rounds};i++)await (await fetch('${{location.origin}}/later/'+i*977%23000)).text();postMessage(1)}})()`])));await new Promise(r=>w.onmessage=r);")),
    ];
    let (sink, rx) = sink();
    for shown in [true, false] {
        let tabs: Vec<_> = cases.iter().map(|(name, script)| {
            let tab = unique_tab();
            let h = open(tab, &sink, &page(&format!("(async()=>{{{script}}})().then(()=>console.log('over'),e=>console.log('over, failed: '+e))")));
            h.send(ToContent::SetActive(shown));
            (name, tab, h)
        }).collect();
        let mut left: Vec<_> = tabs.iter().map(|t| t.1).collect();
        // Where the system stretches timers the sleeps of the pages and of the server take ten times longer:
        // there is time for that, and a slow machine does fewer echoes. A lost wakeup shows first in those:
        // they never pause. (The page tells of them; nothing asks it, which would wake it.)
        let end = Instant::now() + Duration::from_secs(300);
        let ws = tabs.iter().find(|t| *t.0 == "ws").unwrap().1;
        let mut pause = Instant::now() + LIMIT;
        let (mut failed, mut echoes) = (Vec::new(), 0u32);
        while !left.is_empty() {
            let until = if left.contains(&ws) { pause.min(end) } else { end };
            let Ok((_, tab, m)) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) else { break };
            let FromContent::Console(lines) = m else { continue };
            for n in lines.iter().filter_map(|(_, text)| text.strip_prefix("on ")?.parse().ok()) {
                echoes = n;
                pause = Instant::now() + Duration::from_secs(20);
            }
            for (_, text) in lines.iter().filter(|(_, text)| text.starts_with("over")) {
                left.retain(|&t| t != tab);
                if text != "over" { failed.push(text.clone()); }
            }
        }
        let stuck: Vec<_> = tabs.iter().filter(|t| left.contains(&t.1)).map(|t| t.0).collect();
        assert!(stuck.is_empty() && failed.is_empty(), "shown {shown}: never ended: {stuck:?}, failed: {failed:?}, {echoes} echoes");
    }
}

/// Messages that come faster than the page can take them are delivered in
/// batches, in order, and wake it once per batch. (However long that takes: a
/// lost wakeup stops the count.)
#[test]
fn a_burst_of_messages_does_not_wake_the_page_for_each() {
    const MESSAGES: u64 = 20_000;
    let tab = unique_tab();
    let (sink, rx) = sink();
    let start = Instant::now();
    let _h = open(tab, &sink, &page(&format!(
        "let n=0,bad=0;const s=new WebSocket('ws://'+location.host+'/burst/{MESSAGES}');s.onmessage=e=>{{if(e.data==='end')console.log('over '+n+' '+bad);else{{if(e.data!=n++)bad++;if(n%500==0)console.log('on '+n)}}}}")));
    let (mut pause, mut count, mut over) = (Instant::now() + LIMIT, String::from("nothing"), None);
    while over.is_none() {
        let Ok((_, from, m)) = rx.recv_timeout(pause.saturating_duration_since(Instant::now())) else { panic!("the count of {MESSAGES} stopped: {count}") };
        let FromContent::Console(lines) = m else { continue };
        for (_, text) in lines.into_iter().filter(|_| from == tab) {
            if text.starts_with("on ") {
                (pause, count) = (Instant::now() + LIMIT, text);
            } else if text.starts_with("over") {
                over = Some(text);
            }
        }
    }
    assert_eq!(over, Some(format!("over {MESSAGES} 0")));
    // Two turns for each delivery (the first message, and the delivery), and
    // one delivery each 16 ms. The rest is the loading of the page.
    let most = start.elapsed().as_millis() as u64 / 16 * 3 + 100;
    let n = turns(tab);
    eprintln!("{n} turns for {MESSAGES} messages in {:?}", start.elapsed());
    assert!(n < most, "{n} turns for {MESSAGES} messages, {most} expected at most");
}

/// The time limit of an XMLHttpRequest is the page's own business: no result
/// ever comes.
#[test]
fn an_xhr_times_out_with_a_silent_server() {
    let tab = unique_tab();
    let (sink, rx) = sink();
    let _h = open(tab, &sink, &page(
        "const x=new XMLHttpRequest;x.open('GET','/hang');x.send();x.timeout=700;const t=performance.now();x.ontimeout=()=>console.log('timeout '+Math.round(performance.now()-t))"));
    let said = line(&rx, tab, "timeout", LIMIT).expect("the timeout event");
    let ms: u64 = said[8..].parse().unwrap();
    assert!((650..5000).contains(&ms), "{said}");
}
