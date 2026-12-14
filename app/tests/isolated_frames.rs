//! End-to-end desktop iframe isolation through the real UI and renderer IPC.
//! Loopback names on one listener form distinct sites. No external content.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;

fn sites(template: &str, port: u16) -> String {
    template.replace("$A", &format!("http://127.0.0.1:{port}"))
        .replace("$B", &format!("http://localhost:{port}"))
        .replace("$C", &format!("http://next.localhost:{port}"))
}

// Only fixed status codes leave either realm. Never include generated
// bytes or UUIDs in the session driver, postMessage payloads or diagnostics.
const RANDOM_PROBE: &str = r#"<!doctype html><script>
window.randomStatus = (function() {
    function checkView(View, offset, count) {
        var a = new Uint8Array(64), b = new Uint8Array(64);
        a.fill(165);
        b.fill(165);
        var first = new View(a.buffer, offset, count);
        var second = new View(b.buffer, offset, count);
        if (first.byteOffset !== offset || first.byteLength !== 32) return 'view';
        if (crypto.getRandomValues(first) !== first || crypto.getRandomValues(second) !== second) return 'identity';
        for (var i = 0; i < a.length; i++) {
            if (i >= offset && i < offset + 32) continue;
            if (a[i] !== 165 || b[i] !== 165) return 'bounds';
        }
        // Check both halves so filling only the element count in bytes
        // cannot pass for a Uint32Array. Individual bytes may coincide.
        for (var start = offset; start < offset + 32; start += 16) {
            var changedA = false, changedB = false, different = false;
            for (var j = start; j < start + 16; j++) {
                if (a[j] !== 165) changedA = true;
                if (b[j] !== 165) changedB = true;
                if (a[j] !== b[j]) different = true;
            }
            if (!changedA || !changedB) return 'unchanged';
            if (!different) return 'repeated';
        }
        return 'ok';
    }
    try {
        if (!window.crypto || typeof crypto.getRandomValues !== 'function' ||
            typeof crypto.randomUUID !== 'function') return 'api';
        var bytes = checkView(Uint8Array, 9, 32);
        if (bytes !== 'ok') return 'bytes-' + bytes;
        var words = checkView(Uint32Array, 12, 8);
        if (words !== 'ok') return 'words-' + words;
        var a = crypto.randomUUID(), b = crypto.randomUUID();
        var v4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
        if (typeof a !== 'string' || typeof b !== 'string' || !v4.test(a) || !v4.test(b)) return 'uuid-format';
        return a !== b ? 'ok' : 'uuid-repeated';
    } catch (_) {
        return 'exception';
    }
})();
</script>"#;

const RANDOM_OWNER: &str = r#"<script>
window.childStatus = 'pending';
window.addEventListener('message', function(e) {
    var peer = document.getElementById('peer');
    if (peer && e.origin === '$B' && e.source === peer.contentWindow) window.childStatus = e.data;
});
</script><body><iframe id="peer" src="$B/random-peer"></iframe>"#;

const OWNER: &str = r#"<!doctype html><title>owner</title>
<style>iframe{display:block;width:300px;height:90px;border:0}</style>
<script>
localStorage.setItem('slot','owner');
window.received = 'pending';
window.replies = 0;
window.failed = false;
window.addEventListener('load', function() { window.loaded = true; });
window.addEventListener('message', function(e) {
    var peer = document.getElementById('peer');
    if (!peer || e.source !== peer.contentWindow || e.origin !== (e.data === 'landed' ? '$A' : '$B')) {
        window.failed = true;
        return;
    }
    if (e.data === 'ready') {
        try { if (peer.contentWindow.document && peer.contentWindow.document.body) window.failed = true; } catch (_) {}
        peer.contentWindow.postMessage('wrong-target', '$A');
        peer.contentWindow.postMessage('probe', '$B');
    } else if (e.data === 'reply' || e.data === 'again' || e.data === 'fresh' || e.data === 'landed') {
        window.replies++;
        window.received = e.data;
    } else {
        window.failed = true;
    }
});
</script><body>"#;

const FIRST: &str = r#"<!doctype html><body style="margin:0;background:#16c784">remote
<script>
var clean = localStorage.getItem('slot') === null && document.cookie === '';
try { if (parent.document && parent.document.body) clean = false; } catch (_) {}
localStorage.setItem('slot','frame');
document.cookie = 'script_slot=frame; Path=/; Secure; SameSite=None';
window.addEventListener('message', function(e) {
    if (e.data !== 'probe' || e.source !== parent || e.origin !== '$A') clean = false;
    parent.postMessage(clean ? 'reply' : 'failed', '$A');
});
fetch('/audit-first').then(r => r.text()).then(text => {
    parent.postMessage(clean && text === 'ok' ? 'ready' : 'failed', '$A');
});
</script>"#;

const AGAIN: &str = r#"<!doctype html><body>same partition<script>
var retained = localStorage.getItem('slot') === 'frame' && document.cookie === 'script_slot=frame';
parent.postMessage(retained ? 'again' : 'failed', '$A');
</script>"#;

const FRESH: &str = r#"<!doctype html><body>new partition<script>
var clean = localStorage.getItem('slot') === null && document.cookie === '';
parent.postMessage(clean ? 'fresh' : 'failed', '$A');
</script>"#;

const LANDING: &str = r#"<!doctype html><body>redirect target<script>
parent.postMessage(localStorage.getItem('slot') === null ? 'landed' : 'failed', '$A');
</script>"#;

const DENIED: &str = r#"<!doctype html><body>denied<script>
parent.postMessage('denied','*');
fetch('/denied-script-ran');
</script>"#;

// The header sticks until its 760px container ends. Its inner clip and
// the foreground covering part of the fixed iframe move with their layers.
const LAYER_OWNER: &str = r#"<!doctype html>
<style>
html,body{margin:0;background:#2468ac}
iframe{display:block;width:230px;height:100px;border:0}
#fixed{position:fixed;left:40px;top:80px}
header{position:sticky;top:50px;margin-left:350px;width:230px;height:100px}
#clip{overflow:hidden;width:180px;height:68px}
#cover{position:fixed;left:40px;top:80px;width:60px;height:100px;background:#a165bb;z-index:10}
#stripe{position:absolute;left:750px;top:810px;width:50px;height:24px;background:#774422}
</style>
<script>
window.actions = '';
window.addEventListener('message', function(e) {
    if (e.origin !== '$B' || e.data !== 'clicked') return;
    if (e.source === document.getElementById('fixed').contentWindow) window.actions += 'F';
    if (e.source === document.getElementById('sticky').contentWindow) window.actions += 'S';
});
</script>
<body>
<section style="height:760px"><div style="height:240px"></div>
<header><div id="clip"><iframe id="sticky" src="$B/layer-sticky"></iframe></div></header></section>
<iframe id="fixed" src="$B/layer-fixed"></iframe>
<div id="cover" onclick="window.actions+='C'"></div>
<div id="stripe"></div><div style="height:2300px"></div>"#;

fn layer_child(color: &str) -> String {
    format!(r#"<!doctype html><style>html,body{{margin:0;height:100%;background:{color}}}</style>
        <body onclick="parent.postMessage('clicked','$A')"></body>"#)
}

// The outer iframe occupies y=60..240. Its child starts at y=120 and
// extends to y=360, overlapping the owner's input except for ancestor
// clipping. Controls are 160px wide so x=220 samples only solid backgrounds.
const INPUT_OWNER: &str = r#"<!doctype html>
<style>
body{margin:0;height:600px;background:#2468ac}
iframe{display:block;width:300px;height:180px;border:0}
input{display:block;width:160px;height:60px;margin:0;padding:0;border:0}
</style>
<script>
window.reported = 'pending';
window.unexpected = false;
window.ownerKeys = 0;
window.addEventListener('keydown', function() { window.ownerKeys++; });
window.addEventListener('message', function(e) {
    var frame = document.getElementById('middle');
    if (!frame || e.source !== frame.contentWindow || e.origin !== '$B') {
        window.unexpected = true;
        return;
    }
    window.reported = e.data;
});
</script>
<body><div style="height:60px"></div>
<div style="height:180px"><iframe id="middle" src="$B/input-middle"></iframe></div>
<input id="owner">"#;

const INPUT_MIDDLE: &str = r#"<!doctype html>
<style>
body{margin:0;height:300px;background:#cc8811}
input{display:block;width:160px;height:60px;margin:0;padding:0;border:0}
iframe{display:block;width:300px;height:240px;border:0}
</style>
<body><input id="field">
<script>
var field = document.getElementById('field');
field.addEventListener('input', function() { parent.postMessage('middle:' + field.value, '$A'); });
window.addEventListener('message', function(e) {
    var frame = document.getElementById('leaf');
    if (frame && e.source === frame.contentWindow && e.origin === '$A') {
        parent.postMessage(e.data, '$A');
    }
});
</script>
<iframe id="leaf" src="$A/input-leaf"></iframe>"#;

const INPUT_LEAF: &str = r#"<!doctype html>
<style>
body{margin:0;height:800px;background:#33bbee}
input{display:block;width:160px;height:60px;margin:0;padding:0;border:0}
select{display:block;width:160px;height:40px;margin:0;padding:0;border:0}
</style>
<body><input id="field">
<select id="pick">
<option selected value="first">First</option>
<option disabled value="skip">Skip</option>
<option value="last">A very long option label that must stay clipped inside the nested frame and never cover its owner</option>
</select>
<script>
var pick = document.getElementById('pick');
pick.addEventListener('change', function() { parent.postMessage('selected:' + pick.value, '$B'); });
var field = document.getElementById('field');
field.addEventListener('input', function() { parent.postMessage('leaf:' + field.value, '$B'); });
window.addEventListener('scroll', function() { parent.postMessage('scroll:' + window.scrollY, '$B'); });
parent.postMessage('ready', '$B');
</script>"#;

const VIDEO_OWNER: &str = r#"<!doctype html>
<style>
body{margin:0;height:300px;background:#674550}
iframe{display:block;width:200px;height:120px;border:0;margin-left:20px}
</style>
<script>
window.videoResult = 'waiting';
window.badVideoMessage = false;
window.addEventListener('message', e => {
    const frame = document.getElementById('video-child');
    if (!frame || e.source !== frame.contentWindow || e.origin !== new URL(frame.src).origin) {
        window.badVideoMessage = true;
        return;
    }
    window.videoResult = e.data;
});
</script>
<body><div style="height:30px"></div><iframe id="video-child"></iframe>"#;

const VIDEO_CHILD: &str = r#"<!doctype html>
<style>body{margin:0;background:#bc8e42}video{display:block;width:128px;height:96px}</style>
<body><video id="clip" muted></video>
<script>
const video = document.getElementById('clip');
const send = result => parent.postMessage(location.pathname + ':' + result, '$A');
video.addEventListener('error', () => send('media-error-' + video.error.code));
video.addEventListener('ended', () => {
    const quality = video.getVideoPlaybackQuality();
    if (video.videoWidth === 0 || video.currentTime <= 0 || quality.totalVideoFrames <= quality.droppedVideoFrames) {
        send('no-picture');
    } else if (document.cookie !== '' || localStorage.getItem('video-slot') !== null) {
        send('shared-top-state');
    } else {
        requestAnimationFrame(() => requestAnimationFrame(() => send('ready')));
    }
});
const mime = '$MIME';
if (mime) {
    if (!MediaSource.isTypeSupported(mime)) send('unsupported-mse');
    const source = new MediaSource();
    source.addEventListener('sourceopen', () => {
        const buffer = source.addSourceBuffer(mime);
        buffer.addEventListener('error', () => send('append-error'));
        buffer.addEventListener('updateend', () => source.endOfStream(), {once:true});
        fetch('$CLIP').then(response => response.arrayBuffer()).then(bytes => buffer.appendBuffer(bytes))
            .catch(error => send('fetch-or-append-' + error.name));
    }, {once:true});
    video.src = URL.createObjectURL(source);
} else {
    video.src = '$CLIP';
}
video.play().catch(error => send('play-' + error.name));
</script>"#;

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    host: String,
    cookies: Vec<String>,
    range: Option<String>,
}

// A synthetic response gate. Waiting for the actual request avoids using
// renderer startup speed to guess when the grandchild is outstanding.
fn wait_for_request(seen: &Mutex<Vec<Request>>, path: &str) -> std::io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !seen.lock().unwrap().iter().any(|req| req.path == path) {
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn respond(mut stream: TcpStream, port: u16, seen: &Mutex<Vec<Request>>) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new((&stream).take(64 * 1024));
    let mut lines = (&mut reader).lines();
    let Some(start) = lines.next().transpose()? else { return Ok(()) };
    let path = start.split_whitespace().nth(1).unwrap_or("");
    let method = start.split_whitespace().next().unwrap_or("").into();
    let mut record = Request { method, path: path.into(), host: String::new(), cookies: Vec::new(), range: None };
    let mut length: u64 = 0;
    for line in lines {
        let line = line?;
        if line.is_empty() { break; }
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.eq_ignore_ascii_case("host") {
            record.host = value.trim().to_owned();
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap_or(0);
        } else if name.eq_ignore_ascii_case("cookie") {
            record.cookies.extend(value.split(';').map(|s| s.trim().to_owned()));
        } else if name.eq_ignore_ascii_case("range") {
            record.range = Some(value.trim().to_owned());
        }
    }
    std::io::copy(&mut reader.take(length), &mut std::io::sink())?;
    record.cookies.sort();
    let range = record.range.clone();
    seen.lock().unwrap().push(record);

    let clip: Option<(&str, &[u8])> = match path {
        "/video-data-vp9" => Some(("video/webm", include_bytes!("../../crates/media/tests/fixtures/blue-vp9.webm"))),
        "/video-data-av1" => Some(("video/mp4", include_bytes!("../../crates/media/tests/fixtures/red-av1-frag.mp4"))),
        #[cfg(all(windows, feature = "lab-h264"))]
        "/video-data-avc-green" => Some(("video/mp4", include_bytes!("../../crates/media/tests/fixtures/green-h264-frag.mp4"))),
        #[cfg(all(windows, feature = "lab-h264"))]
        "/video-data-avc-blue" => Some(("video/mp4", include_bytes!("../../crates/media/tests/fixtures/blue-h264-bframes-frag.mp4"))),
        _ => None,
    };
    if let Some((mime, bytes)) = clip {
        return serve_clip(&mut stream, mime, bytes, range.as_deref());
    }

    let mut status = "200 OK";
    let mut headers = "";
    let mut content_type = "Content-Type: text/html\r\n";
    let body = match path {
        "/random-owner" => format!("{RANDOM_PROBE}{RANDOM_OWNER}"),
        "/random-peer" => format!("{RANDOM_PROBE}<body>peer<script>parent.postMessage(window.randomStatus, '$A');</script>"),
        "/bench-start" => {
            status = "302 Found";
            headers = "Location: $A/bench-owner\r\n";
            String::new()
        }
        "/bench-owner" => r#"<!doctype html><style>
            body{margin:0}iframe{display:block;width:200px;height:120px;border:0}
            </style><script>
            window.addEventListener('message', e => {
                if (e.origin === '$B' && e.source === document.getElementById('peer').contentWindow)
                    window.answer = e.data;
            });
            window.addEventListener('load', () => { window.complete = true; });
            </script><iframe id="peer" src="$B/bench-peer"></iframe>"#.into(),
        "/bench-peer" => r#"<!doctype html><body style="margin:0;background:#16c784">
            <script>parent.postMessage('received','$A');</script>"#.into(),
        "/opaque-owner" => r#"<!doctype html>
            <script src="$B/classic"></script>
            <script>
            window.opaqueResult = 'waiting';
            function shouldFail(path) {
                return fetch('$B/' + path, {mode:'no-cors'}).then(
                    () => false, err => err instanceof TypeError);
            }
            function shouldBeEmpty(path) {
                return fetch('$B/' + path, {mode:'no-cors'}).then(r => {
                    let hidden = r.type === 'opaque' && r.status === 0 && !r.headers.has('X-Value') && !r.url;
                    return r.text().then(text => hidden && text === '');
                });
            }
            Promise.all([shouldFail('labeled-json'), shouldFail('padded-data'),
                shouldFail('missing-nosniff'), shouldBeEmpty('missing-type'), shouldBeEmpty('opaque-js'),
                shouldBeEmpty('empty-type-text'), shouldFail('error-json')])
                .then(results => { window.opaqueResult = results.join(','); },
                    () => { window.opaqueResult = 'unexpected'; });
            </script>"#.into(),
        "/classic" => {
            content_type = "Content-Type: application/json\r\n";
            format!("{}'use strict'; window.ran = 1;", " ".repeat(2048))
        }
        "/opaque-js" => {
            content_type = "Content-Type: text/javascript\r\n";
            headers = "X-Value: hidden\r\n";
            "window.ran = 2;".into()
        }
        // A 200 with a blank MIME field and a 404 with a JSON error body
        // are different inputs. Check both using a real cross-origin Fetch.
        "/empty-type-text" => {
            content_type = "Content-Type:\r\n";
            headers = "X-Value: hidden\r\n";
            "A line of plain text.".into()
        }
        "/error-json" => {
            status = "404 Not Found";
            content_type = "Content-Type: application/json\r\n";
            r#"{"error":"missing"}"#.into()
        }
        "/labeled-json" | "/padded-data" | "/missing-nosniff" | "/missing-type" => {
            content_type = match path {
                "/labeled-json" => "Content-Type: application/json\r\n",
                "/padded-data" => "Content-Type: text/plain\r\n",
                _ => "",
            };
            headers = if path == "/missing-nosniff" {
                "X-Content-Type-Options: nosniff\r\n"
            } else {
                "X-Value: hidden\r\n"
            };
            format!(r#"{}{{"value":100}}"#, " ".repeat(2048))
        }
        "/seed" => {
            headers = "Set-Cookie: network_slot=top; Path=/; HttpOnly; Secure; SameSite=None\r\n";
            "<!doctype html><title>seed</title>".into()
        }
        "/owner" => format!(r#"{OWNER}
            <iframe id="peer" src="$B/first"></iframe>
            <iframe src="$B/xfo"></iframe>
            <iframe src="$B/csp"></iframe>"#),
        "/first" => {
            headers = "Set-Cookie: network_slot=frame; Path=/; HttpOnly; Secure; SameSite=None\r\n";
            FIRST.into()
        }
        "/input-owner" => INPUT_OWNER.into(),
        "/input-middle" => INPUT_MIDDLE.into(),
        "/input-leaf" => INPUT_LEAF.into(),
        "/layer-owner" => LAYER_OWNER.into(),
        "/layer-fixed" => layer_child("#cc8811"),
        "/layer-sticky" => layer_child("#33bbee"),
        "/video-owner" => VIDEO_OWNER.into(),
        "/video-vp9" => video_document("/video-data-vp9", ""),
        "/video-av1" => video_document("/video-data-av1", r#"video/mp4; codecs="av01.0.00M.08""#),
        #[cfg(all(windows, feature = "lab-h264"))]
        "/video-avc-green" => video_document("/video-data-avc-green", ""),
        #[cfg(all(windows, feature = "lab-h264"))]
        "/video-avc-blue" => video_document("/video-data-avc-blue", r#"video/mp4; codecs="avc1.64000A""#),
        "/renew-owner" => r#"<!doctype html><script>
            window.stage = 'waiting';
            window.addEventListener('message', function(e) {
                if (e.source !== document.getElementById('peer').contentWindow) return;
                if (e.origin === '$B' && e.data === 'first') window.stage = 'first';
                if (e.origin === '$C' && e.data === 'second') window.stage = 'second';
                if (e.origin === '$C' && e.data === 'pong') window.stage = 'pong';
            });
            </script><body><iframe id="peer" src="$B/renew-first"></iframe>"#.into(),
        "/renew-first" => "<!doctype html><script>parent.postMessage('first','$A')</script>".into(),
        "/renew-second" => r#"<!doctype html><script>
            window.addEventListener('message', function(e) {
                if (e.source === parent && e.origin === '$A' && e.data === 'ping') parent.postMessage('pong','$A');
            });
            parent.postMessage('second','$A');
            </script>"#.into(),
        "/audit-first" => "ok".into(),
        "/load-owner" => r#"<!doctype html><body>
            <iframe id="peer" src="$B/load-middle"></iframe>
            <script>
            window.frameLoads = 0;
            window.ownerLoads = 0;
            var peer = document.getElementById('peer');
            peer.addEventListener('load', function() { window.frameLoads++; });
            window.addEventListener('load', function() { window.ownerLoads++; });
            window.addEventListener('message', function(e) {
                if (e.source === peer.contentWindow && e.origin === '$C') window.stage = e.data;
            });
            </script>"#.into(),
        "/load-middle" => r#"<!doctype html><body>
            <iframe src="$C/load-leaf"></iframe>
            <form method="post" action="/load-move"><input name=x value=42></form>
            <script>
            window.addEventListener('message', function(e) {
                if (e.source === parent && e.origin === '$A' && e.data === 'move') {
                    document.querySelector('form').submit();
                }
            });
            </script>"#.into(),
        "/load-state" => {
            wait_for_request(seen, "/load-leaf")?;
            "pending".into()
        }
        "/load-leaf" => {
            wait_for_request(seen, "/load-release")?;
            "<!doctype html><body>leaf".into()
        }
        "/load-release" => "ok".into(),
        "/load-move" => {
            status = "303 See Other";
            headers = "Location: $C/load-landed\r\n";
            String::new()
        }
        "/load-landed" => r#"<!doctype html><body>landed<script>
            window.addEventListener('message', function(e) {
                if (e.source === parent && e.origin === '$A' && e.data === 'deny') location.href = '/xfo';
            });
            parent.postMessage('landed','$A');
            </script>"#.into(),
        "/again" => AGAIN.into(),
        "/xfo" => {
            headers = "X-Frame-Options: DENY\r\n";
            DENIED.into()
        }
        "/csp" => {
            headers = "Content-Security-Policy: frame-ancestors 'none'\r\n";
            DENIED.into()
        }
        "/replacement" => format!(r#"{OWNER}<iframe id="peer" src="$B/fresh"></iframe>"#),
        "/fresh" => FRESH.into(),
        "/redirect" => {
            status = "302 Found";
            headers = "Location: $A/landing\r\n";
            String::new()
        }
        "/landing" => LANDING.into(),
        "/verify" => "<!doctype html><title>verify</title>".into(),
        _ => {
            status = "404 Not Found";
            String::new()
        }
    };
    let (body, headers) = (sites(&body, port), sites(headers, port));
    write!(stream, "HTTP/1.1 {status}\r\n{content_type}Cache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn video_document(clip: &str, mime: &str) -> String {
    VIDEO_CHILD.replace("$CLIP", clip).replace("$MIME", mime)
}

fn serve_clip(stream: &mut TcpStream, mime: &str, bytes: &[u8], range: Option<&str>) -> std::io::Result<()> {
    let total = bytes.len();
    let bytes = if let Some(range) = range {
        let start = range.strip_prefix("bytes=").and_then(|r| r.strip_suffix('-'))
            .and_then(|start| start.parse::<usize>().ok()).filter(|&start| start < total);
        let Some(start) = start else {
            return write!(stream, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\n", total - 1)?;
        &bytes[start..]
    } else {
        write!(stream, "HTTP/1.1 200 OK\r\n")?;
        bytes
    };
    write!(stream, "Content-Type: {mime}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len())?;
    stream.write_all(bytes)
}

// Keep B's original top-level process alive throughout. A fresh top document
// on A must lose its old embedded B partition, including both cookie paths.
// Replacing B with a redirected A must still use an embedded process.
const SCRIPT: &str = r#"open $B/seed
wait-load 20
expect-eval document.title seed
eval localStorage.setItem('slot','top');document.cookie='script_slot=top; Path=/; Secure; SameSite=None';true
expect-eval document.cookie script_slot=top
newtab $A/owner
wait-load 20
expect-tabs 2
expect-process-key http://127.0.0.1
wait-eval window.loaded true
wait-eval window.received reply
expect-frames 1
expect-eval window.failed false
expect-eval window.replies 1
eval document.getElementById('peer').src='$B/again';true
wait-eval window.received again
expect-frames 1
expect-eval window.replies 2
expect-eval window.failed false
eval document.getElementById('peer').remove();true
expect-frames 0
open $A/replacement
wait-load 20
wait-eval window.loaded true
wait-eval window.received fresh
expect-frames 1
eval document.getElementById('peer').src='$B/redirect';true
wait-eval window.received landed
expect-frames 1
expect-url $A/replacement
expect-eval window.replies 2
expect-eval window.failed false
expect-eval localStorage.getItem('slot') owner
expect-tabs 2
tabs
close-tab
expect-tabs 1
expect-frames 0
expect-eval localStorage.getItem('slot') top
expect-eval document.cookie script_slot=top
open $B/verify
wait-load 20
expect-eval document.title verify
expect-eval localStorage.getItem('slot') top
expect-eval document.cookie script_slot=top
expect-frames 0"#;

#[test]
fn parallel_sessions_own_distinct_scratch_directories() {
    let handles: Vec<_> = (0..8).map(|_| thread::spawn(|| {
        let dir = scratch_dir("parallel");
        File::create_new(dir.0.join("script")).unwrap();
        dir
    })).collect();
    let mut dirs: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    while let Some(dir) = dirs.pop() {
        let path = dir.0.clone();
        assert!(path.join("script").is_file());
        drop(dir);
        assert!(!path.exists());
        assert!(dirs.iter().all(|other| other.0.join("script").is_file()));
    }
}

struct Browser(Child);
impl Drop for Browser {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn run_session(script_for: impl FnOnce(&Path) -> String) -> String {
    inspect_session(script_for, 12, |_| {})
}

fn inspect_session(script_for: impl FnOnce(&Path) -> String, limit: usize, inspect: impl FnOnce(&Path)) -> String {
    let report = inspect_browser(limit, |cmd, dir| {
        let script = dir.join("script");
        fs::write(&script, script_for(dir)).unwrap();
        cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
    }, inspect);
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    report
}

fn inspect_browser(limit: usize, configure: impl FnOnce(&mut Command, &Path), inspect: impl FnOnce(&Path)) -> String {
    let dir = scratch_dir("isolated-frames");
    let (out, err) = (dir.0.join("stdout"), dir.0.join("stderr"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_rabbithole"));
    command.env_remove("RH_H264_LAB");
    configure(&mut command, &dir.0);
    let child = command
        .env("RH_MULTIPROCESS", "1")
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_RENDERER_LIMIT", limit.to_string())
        .env("RH_DISK_CACHE", "0")
        .env_remove("RH_SANDBOX")
        .env_remove("RH_NO_CORS")
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("TMPDIR", &dir.0).env("TEMP", &dir.0).env("TMP", &dir.0)
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(File::create(&err).unwrap())
        .spawn().unwrap();
    let mut browser = Browser(child);
    let deadline = Instant::now() + Duration::from_secs(150);
    let status = loop {
        if let Some(status) = browser.0.try_wait().unwrap() { break status; }
        assert!(Instant::now() < deadline, "session timeout\n{}\n{}", fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
        thread::sleep(Duration::from_millis(25));
    };
    let report = fs::read_to_string(out).unwrap();
    let errors = fs::read_to_string(err).unwrap();
    assert!(status.success(), "{status}\n{report}\n{errors}");
    for failure in ["DeleteAppContainerProfile failed", "did not confirm termination", "timed out waiting for", "timed out before Sandbox"] {
        assert!(!errors.contains(failure), "{errors}");
    }
    inspect(&dir.0);
    report
}

fn loopback_session(script: &str, limit: usize, inspect: impl FnOnce(&Path)) -> (String, u16, Vec<Request>) {
    loopback(|port| inspect_session(|_| sites(script, port), limit, inspect))
}

fn loopback(run: impl FnOnce(u16) -> String) -> (String, u16, Vec<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Mutex::new(Vec::new());
    let report = thread::scope(|scope| {
        let seen = &requests;
        let (_stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        scope.spawn(move || {
                            // A denied or redirected navigation may close its connection early.
                            let _ = respond(stream, port, seen);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if !matches!(stopped.recv_timeout(Duration::from_millis(5)), Err(mpsc::RecvTimeoutError::Timeout)) { break; }
                    }
                    Err(e) => panic!("test server: {e}"),
                }
            }
        });
        run(port)
    });
    (report, port, requests.into_inner().unwrap())
}

#[test]
fn desktop_iframe_load_waits_for_grandchild_and_repeats_once_per_self_navigation() {
    let script = r#"open $A/load-owner
wait-load 20
eval fetch('/load-state').then(r=>r.text()).then(s=>window.stage=s);true
wait-eval window.stage pending
expect-eval window.frameLoads 0
expect-eval window.ownerLoads 0
eval fetch('/load-release');true
wait-eval window.frameLoads 1
wait-eval window.ownerLoads 1
expect-frames 2
eval document.getElementById('peer').contentWindow.postMessage('move','$B');true
wait-eval window.stage landed
wait-eval window.frameLoads 2
expect-frames 1
eval document.getElementById('peer').contentWindow.postMessage('deny','$C');true
wait-eval window.frameLoads 3
expect-frames 0
expect-eval window.ownerLoads 1
expect-eval window.frameLoads 3
expect-url $A/load-owner"#;
    let (_, _, requests) = loopback_session(script, 12, |_| {});
    for path in ["/load-middle", "/load-leaf", "/load-release", "/load-move", "/load-landed", "/xfo"] {
        let methods: Vec<_> = requests.iter().filter(|req| req.path == path).map(|req| req.method.as_str()).collect();
        assert_eq!(methods, [if path == "/load-move" { "POST" } else { "GET" }], "{path}: {requests:?}");
    }
    assert!(requests.iter().all(|r| r.path != "/denied-script-ran"), "{requests:?}");
}

#[test]
fn desktop_protected_renderers_provide_web_crypto_randomness() {
    let script = r#"open $A/random-owner
wait-load 20
expect-eval window.randomStatus ok
wait-eval window.childStatus!=='pending' true
expect-eval window.childStatus ok
expect-frames 1
expect-tabs 1
tabs"#;
    let (report, port, requests) = loopback_session(script, 12, |_| {});
    let owner = report.lines().find(|line| line.starts_with("  tab ")).expect("owner process");
    let peer = report.lines().find(|line| line.starts_with("  isolated-frame ")).expect("isolated process");
    assert!(owner.contains(" site=http://127.0.0.1 "), "{report}");
    assert!(peer.contains(" site=http://localhost "), "{report}");
    assert_ne!(sandboxed_pid(owner, &report), sandboxed_pid(peer, &report), "{report}");
    for (path, host) in [("/random-owner", "127.0.0.1"), ("/random-peer", "localhost")] {
        let hits: Vec<_> = requests.iter().filter(|r| r.path == path).collect();
        assert_eq!(hits.len(), 1, "{path}");
        assert_eq!(hits[0].host, format!("{host}:{port}"));
    }
}

#[test]
fn desktop_frames_isolate_processes_messages_and_per_document_storage() {
    let (report, port, requests) = loopback_session(SCRIPT, 12, |_| {});
    let frames = report.lines().filter(|l| l.starts_with("  isolated-frame ")).collect::<Vec<_>>();
    assert_eq!(frames.len(), 4, "{report}");
    for (line, site) in frames.iter().zip(["localhost", "localhost", "localhost", "127.0.0.1"]) {
        assert!(line.contains(&format!(" site=http://{site} ")), "{report}");
        #[cfg(windows)]
        assert!(line.ends_with("sandbox=restricted token+LPAC+job+Win32k lockdown"), "{report}");
        #[cfg(target_os = "linux")]
        assert!(line.contains("sandbox=no_new_privs") && line.contains("seccomp"), "{report}");
        #[cfg(target_os = "macos")]
        assert!(line.ends_with("sandbox=seatbelt"), "{report}");
    }

    let one = |path: &str| {
        let found = requests.iter().filter(|req| req.path == path).collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{path} must be fetched once, got {requests:?}");
        found[0]
    };
    for path in ["/seed", "/first", "/xfo", "/csp", "/audit-first", "/again", "/fresh", "/redirect", "/verify"] {
        assert_eq!(one(path).host, format!("localhost:{port}"), "{path}");
    }
    for path in ["/owner", "/replacement", "/landing"] {
        assert_eq!(one(path).host, format!("127.0.0.1:{port}"), "{path}");
    }
    assert!(requests.iter().all(|r| r.path != "/denied-script-ran"), "{requests:?}");
    for path in ["/first", "/fresh", "/redirect"] {
        assert!(one(path).cookies.is_empty(), "{path} received another document's cookies");
    }
    for path in ["/audit-first", "/again"] {
        assert_eq!(one(path).cookies, ["network_slot=frame", "script_slot=frame"], "{path}");
    }
    assert_eq!(one("/verify").cookies, ["network_slot=top", "script_slot=top"]);
}


#[test]
fn desktop_iframe_src_replaces_the_sole_embedded_site_at_the_limit() {
    // A uses the only top-level slot. The same iframe must move B to C
    // with one embedded slot, even if B's forwarder has not drained yet.
    let script = r#"open $A/renew-owner
wait-load 20
wait-eval window.stage first
expect-frames 1
eval document.getElementById('peer').src='$C/renew-second';true
wait-eval window.stage second
expect-frames 1
eval document.getElementById('peer').style.width='320px';true
eval document.getElementById('peer').contentWindow.postMessage('ping','$C');true
wait-eval window.stage pong
expect-frames 1
expect-url $A/renew-owner
expect-process-key http://127.0.0.1
expect-tabs 1"#;
    let (report, port, requests) = loopback_session(script, 1, |_| {});
    let frames: Vec<_> = report.lines().filter(|l| l.starts_with("  isolated-frame ")).collect();
    assert_eq!(frames.len(), 3, "{report}");
    for (frame, site) in frames.iter().zip(["localhost", "next.localhost", "next.localhost"]) {
        assert!(frame.contains(&format!(" site=http://{site} ")), "{report}");
    }
    let pids: Vec<_> = frames.iter().map(|line| line.split_whitespace().nth(1).unwrap()).collect();
    // The first process may have exited and its numeric PID been recycled.
    // Geometry alone must keep the second process and its live document.
    assert_eq!(pids[1], pids[2], "{report}");
    for (path, host) in [("/renew-owner", "127.0.0.1"), ("/renew-first", "localhost"), ("/renew-second", "next.localhost")] {
        let hits: Vec<_> = requests.iter().filter(|req| req.path == path).collect();
        assert_eq!(hits.len(), 1, "{requests:?}");
        assert_eq!(hits[0].host, format!("{host}:{port}"));
    }
}

// Click below the visible part of the leaf first. Keep an editor alive in
// the owner so an accidental fallback after removing the focused subtree
// changes a value we can observe. Only a new owner click may resume typing.
const INPUT_SCRIPT: &str = r#"open $A/input-owner
wait-load 20
wait-eval window.reported ready
expect-frames 2
shot nested
click 60 265
type root
expect-eval document.getElementById('owner').value root
click 60 85
type mid
wait-eval window.reported middle:mid
click 60 145
type leaf
wait-eval window.reported leaf:leaf
key Backspace
wait-eval window.reported leaf:lea
wheel 220 180 0 48
wait-eval window.reported scroll:48
expect-eval window.scrollY 0
expect-eval window.unexpected false
expect-eval window.ownerKeys 0
expect-eval document.getElementById('owner').value root
eval document.getElementById('middle').remove();true
expect-frames 0
key z
type dropped
expect-eval window.ownerKeys 0
expect-eval document.getElementById('owner').value root
shot removed
click 60 265
key End
type ok
expect-eval window.ownerKeys 1
expect-eval document.getElementById('owner').value rootok
expect-eval window.unexpected false
expect-tabs 1"#;

#[test]
fn desktop_fixed_and_sticky_frames_follow_scroll_between_repaints() {
    // Wheel and shot run without draining renderer replies. The first
    // scrollY query can reply before the worker flushes its batch. The
    // second runs in a later batch, after that flush, without a timed wait.
    let script = r#"open $A/layer-owner
wait-load 20
expect-frames 2
wait-eval document.readyState complete
expect-eval window.scrollY 0
shot initial
wheel 990 440 0 340
shot pinned
wait-eval window.scrollY 340
expect-eval window.scrollY 340
shot pinned-settled
click 80 130
wait-eval window.actions C
click 190 130
wait-eval window.actions CF
click 400 90
wait-eval window.actions CFS
wheel 990 440 0 310
shot edge
wait-eval window.scrollY 650
expect-eval window.scrollY 650
shot edge-settled
wheel 990 440 0 130
shot outside
wait-eval window.scrollY 780
expect-eval window.scrollY 780
shot outside-settled
wheel 990 440 0 -440
shot returned
click 400 90
wait-eval window.actions CFSS
expect-eval window.scrollY 340
shot returned-settled
wheel 990 440 0 -340
shot initial-again
wait-eval window.scrollY 0
expect-eval window.scrollY 0
shot final
expect-frames 2"#;
    loopback_session(script, 12, |dir| {
        let owner = [0x24, 0x68, 0xac];
        let fixed = [0xcc, 0x88, 0x11];
        let sticky = [0x33, 0xbb, 0xee];
        let cover = [0xa1, 0x65, 0xbb];
        let first = image::open(dir.join("initial.png")).unwrap().into_rgb8();
        let top = (0..first.height()).find(|&y| first.get_pixel(990, y).0 == owner).unwrap();
        for (name, header) in [
            ("initial", Some(240)), ("pinned", Some(50)), ("pinned-settled", Some(50)),
            ("edge", Some(10)), ("edge-settled", Some(10)),
            ("outside", None), ("outside-settled", None),
            ("returned", Some(50)), ("returned-settled", Some(50)),
            ("initial-again", Some(240)), ("final", Some(240)),
        ] {
            let shot = image::open(dir.join(format!("{name}.png"))).unwrap().into_rgb8();
            // Row 820 of the document is inside both the first raster and
            // the one at scroll 780. Check it on the two visits to 340 so a
            // no-op scroll cannot masquerade as correctly pinned layers.
            let stripe = if header == Some(50) { [0x77, 0x44, 0x22] } else { owner };
            assert_eq!(shot.get_pixel(770, top + 480).0, stripe, "{name} document scroll");
            for y in 0..350 {
                let pinned = (80..180).contains(&y);
                let visible = header.is_some_and(|start| (start..start + 68).contains(&y));
                for (x, expected) in [
                    (80, if pinned { cover } else { owner }),
                    (190, if pinned { fixed } else { owner }),
                    (400, if visible { sticky } else { owner }),
                    (529, if visible { sticky } else { owner }),
                    (530, owner),
                ] {
                    assert_eq!(shot.get_pixel(x, top + y).0, expected, "{name} at {x},{y}");
                }
            }
        }
    });
}

#[test]
fn desktop_nested_frames_clip_and_revoke_input_with_their_surfaces() {
    let (report, port, requests) = loopback_session(INPUT_SCRIPT, 12, |dir| {
        let nested = image::open(dir.join("nested.png")).unwrap().into_rgb8();
        let removed = image::open(dir.join("removed.png")).unwrap().into_rgb8();
        // Locate the viewport independently of the platform's browser chrome.
        let owner = [0x24, 0x68, 0xac];
        let middle = [0xcc, 0x88, 0x11];
        let leaf = [0x33, 0xbb, 0xee];
        let top = (0..nested.height()).find(|&y| nested.get_pixel(220, y).0 == owner).unwrap();
        for (dy, expected) in [(25, owner), (85, middle), (145, leaf), (220, leaf), (265, owner)] {
            assert_eq!(nested.get_pixel(220, top + dy).0, expected, "nested at y={dy}");
            assert_eq!(removed.get_pixel(220, top + dy).0, owner, "removed at y={dy}");
        }
    });
    let frames: Vec<_> = report.lines().filter(|l| l.starts_with("  isolated-frame ")).collect();
    assert_eq!(frames.len(), 2, "{report}");
    for (path, host) in [("/input-owner", "127.0.0.1"), ("/input-middle", "localhost"), ("/input-leaf", "127.0.0.1")] {
        let found: Vec<_> = requests.iter().filter(|r| r.path == path).collect();
        assert_eq!(found.len(), 1, "{requests:?}");
        assert_eq!(found[0].host, format!("{host}:{port}"));
    }
    for host in ["localhost", "127.0.0.1"] {
        assert!(frames.iter().any(|line| line.contains(&format!(" site=http://{host} "))), "{report}");
    }
    assert_ne!(frames[0].split_whitespace().nth(1), frames[1].split_whitespace().nth(1), "{report}");
}

#[test]
fn desktop_local_documents_only_access_the_explicit_selection() {
    let report = run_session(|dir| {
        let pages = dir.join("pages");
        fs::create_dir(&pages).unwrap();
        fs::write(pages.join("one.html"), r#"<!doctype html><title>one</title>
            <a href="two.html">sibling</a><script src="asset.js"></script>"#).unwrap();
        fs::write(pages.join("asset.js"), "window.included = 'yes';").unwrap();
        fs::write(pages.join("two.html"), "<!doctype html><title>two</title>").unwrap();
        let base = pages.canonicalize().unwrap().to_str().unwrap().replace('\\', "/");
        let base = base.strip_prefix("//?/").unwrap_or(&base).replace('%', "%25")
            .replace('#', "%23").replace('?', "%3F").replace(' ', "%20");
        #[cfg(windows)]
        let base = format!("/{base}");
        format!("open file://{base}/one.html
wait-load 20
expect-process-key file://
expect-eval document.title one
expect-eval typeof window.included undefined
click-text sibling
wait-load 20
expect-eval document.title one
expect-tabs 1
newtab file://{base}/two.html
wait-load 20
expect-eval document.title two
expect-tabs 2
tabs
tab 0
open file://{base}/two.html
wait-load 20
expect-eval document.title two
open file://{base}/
wait-load 20
click-text one.html
wait-load 20
expect-eval document.title one
expect-eval window.included yes
click-text sibling
wait-load 20
expect-eval document.title two
expect-tabs 2")
    });
    let pids: Vec<_> = report.lines().filter(|l| l.starts_with("  tab ") && l.contains(" site=file:// "))
        .filter_map(|line| line.split_once(" pid=")?.1.split_whitespace().next()?.parse::<u32>().ok()).collect();
    assert_eq!(pids.len(), 2, "{report}");
    assert_ne!(pids[0], pids[1], "{report}");
}

#[test]
fn desktop_opaque_fetches_never_expose_data_and_ambiguous_scripts_need_a_full_parse() {
    let script = r#"open $A/opaque-owner
wait-load 20
expect-process-key http://127.0.0.1
wait-eval window.opaqueResult true,true,true,true,true,true,true
expect-eval window.ran 1
tabs"#;
    let (report, port, requests) = loopback_session(script, 12, |_| {});
    for name in [
        "classic", "opaque-js", "labeled-json", "padded-data", "missing-nosniff",
        "missing-type", "empty-type-text", "error-json",
    ] {
        let path = format!("/{name}");
        let mut matches = requests.iter().filter(|r| r.path == path);
        assert_eq!(matches.next().expect("requested cross-site fixture").host, format!("localhost:{port}"));
        assert!(matches.next().is_none(), "{name}: repeated request");
    }
    #[cfg(windows)]
    assert!(report.contains("restricted token+LPAC+job+Win32k lockdown"), "{report}");
    assert!(report.contains("crashes: 0"), "{report}");
}

#[test]
fn desktop_nested_select_and_focus_follow_the_visible_control() {
    // Leaf spans y=120..360, clipped by its parent at y=240. After scrolling
    // 48px the clicked point is gone but 12px of the editor remain. At 96px
    // none of the control is visible. A hidden edit must not be replayed.
    let script = r#"open $A/input-owner
wait-load 20
wait-eval window.reported ready
expect-frames 2
shot before
click 60 196
shot popup
key ArrowDown
key Enter
wait-eval window.reported selected:last
click 60 145
type a
wait-eval window.reported leaf:a
newtab $A/verify
wait-load 20
close-tab
expect-frames 2
shot resumed
type b
wait-eval window.reported leaf:ab
wheel 220 180 0 48
wait-eval window.reported scroll:48
shot partial
type c
wait-eval window.reported leaf:abc
wheel 220 180 0 48
wait-eval window.reported scroll:96
shot hidden
type dropped
wheel 220 180 0 -96
wait-eval window.reported scroll:0
shot visible
type d
wait-eval window.reported leaf:abcd
expect-eval window.ownerKeys 0
expect-eval window.unexpected false
expect-tabs 1"#;
    loopback_session(script, 12, |dir| {
        let before = image::open(dir.join("before.png")).unwrap().into_rgb8();
        let popup = image::open(dir.join("popup.png")).unwrap().into_rgb8();
        let top = (0..before.height()).find(|&y| before.get_pixel(220, y).0 == [0x24, 0x68, 0xac]).unwrap();
        assert_ne!(before.get_pixel(220, top + 145), popup.get_pixel(220, top + 145));
        for (x, y) in [(220, 110), (220, 241), (220, 265), (305, 145), (340, 190)] {
            assert_eq!(before.get_pixel(x, top + y), popup.get_pixel(x, top + y), "popup escaped at {x},{y}");
        }
    });
}

const VIDEO_SCRIPT: &str = r#"open $B/seed
wait-load 20
expect-eval document.title seed
eval localStorage.setItem('video-slot','top');document.cookie='script_slot=top; Path=/; Secure; SameSite=None';true
expect-eval document.cookie script_slot=top
newtab $A/video-owner
wait-load 20
expect-process-key http://127.0.0.1
eval document.getElementById('video-child').src='$B/video-$FIRST';true
wait-eval window.videoResult /video-$FIRST:ready
expect-frames 1
tabs
shot first
eval window.videoResult='waiting';document.getElementById('video-child').src='$C/video-$SECOND';true
wait-eval window.videoResult /video-$SECOND:ready
expect-frames 1
tabs
shot second
eval document.getElementById('video-child').remove();true
expect-frames 0
expect-eval window.badVideoMessage false
shot removed
tab 0
open $B/verify
wait-load 20
expect-eval document.title verify
expect-eval localStorage.getItem('video-slot') top
expect-eval document.cookie script_slot=top"#;

fn sandboxed_pid(line: &str, report: &str) -> u32 {
    let layers = line.split_once(" sandbox=").unwrap().1.split(" rss=").next().unwrap();
    #[cfg(windows)]
    assert_eq!(layers, "restricted token+LPAC+job+Win32k lockdown", "{report}");
    #[cfg(target_os = "linux")]
    assert!(layers.starts_with("no_new_privs+") && layers.split('+').any(|l| l == "seccomp"), "{report}");
    #[cfg(target_os = "macos")]
    assert_eq!(layers, "seatbelt", "{report}");
    let pid: u32 = line.split_once(" pid=").unwrap().1.split_whitespace().next().unwrap().parse().unwrap();
    assert_ne!(pid, 0, "{report}");
    pid
}

fn assert_video_shots(dir: &Path, first_channel: usize, second_channel: usize) {
    let owner = [0x67, 0x45, 0x50];
    let backdrop = |image: &image::RgbImage| {
        (0..image.height()).find(|&y| image.get_pixel(240, y).0 == owner).expect("owner viewport")
    };
    for (name, channel) in [("first", first_channel), ("second", second_channel)] {
        let image = image::open(dir.join(format!("{name}.png"))).unwrap().into_rgb8();
        let top = backdrop(&image);
        // The middle of the video is within the iframe's clip. The other
        // sample is outside the iframe and must still belong to the owner.
        let pixel = image.get_pixel(84, top + 78).0;
        assert!(pixel.iter().enumerate().all(|(i, c)| i == channel || pixel[channel] > c.saturating_add(100)),
            "{name} composite contains {pixel:?} at the center of the video");
        assert_eq!(image.get_pixel(240, top + 78).0, owner);
    }
    let removed = image::open(dir.join("removed.png")).unwrap().into_rgb8();
    assert_eq!(removed.get_pixel(84, backdrop(&removed) + 78).0, owner);
}

fn check_isolated_video(first: (&str, usize), second: (&str, usize), avc_lab: bool) {
    let (report, port, requests) = loopback(|port| {
        inspect_browser(12, |command, dir| {
            // Some desktop builds prefer the native AVC decoder in MSE.
            // Keep the advertised AV1 path available to this probe.
            command.env("RH_VIDEO_CODECS", "all");
            if avc_lab {
                command.env("RH_H264_LAB", "1");
            }
            let script = sites(VIDEO_SCRIPT, port).replace("$FIRST", first.0).replace("$SECOND", second.0);
            let path = dir.join("script");
            fs::write(&path, script).unwrap();
            command.arg("ui-session").arg(path).arg("--shots").arg(dir);
        }, |dir| assert_video_shots(dir, first.1, second.1))
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    #[cfg(windows)]
    assert!(report.lines().any(|line| line == "rejected renderer messages: 0"), "{report}");
    let embedded: Vec<_> = report.lines().filter(|line| line.starts_with("  isolated-frame ")).collect();
    let top: Vec<_> = report.lines().filter(|line| line.starts_with("  tab ")).collect();
    assert_eq!(embedded.len(), 2, "{report}");
    assert_eq!(top.len(), 4, "{report}");
    for (i, site) in ["localhost", "next.localhost"].iter().enumerate() {
        assert!(embedded[i].contains(&format!(" site=http://{site} ")), "{report}");
        let child = sandboxed_pid(embedded[i], &report);
        let first_top = sandboxed_pid(top[2 * i], &report);
        let second_top = sandboxed_pid(top[2 * i + 1], &report);
        assert_ne!(first_top, second_top, "{report}");
        assert!(child != first_top && child != second_top, "{report}");
    }

    for (clip, host, ranged) in [(first.0, "localhost", true), (second.0, "next.localhost", false)] {
        let page = format!("/video-{clip}");
        let data = format!("/video-data-{clip}");
        assert!(requests.iter().any(|request| request.path == page), "{requests:?}");
        let mut fetched_clip = false;
        for request in requests.iter().filter(|r| r.path == page || r.path == data) {
            assert_eq!(request.host, format!("{host}:{port}"), "{request:?}");
            assert_eq!(request.method, "GET", "{request:?}");
            assert!(request.cookies.is_empty(), "media request inherited top-level cookies: {request:?}");
            if request.path == data {
                fetched_clip = true;
                assert_eq!(request.range.is_some(), ranged, "{request:?}");
            }
        }
        assert!(fetched_clip, "{data} was not fetched: {requests:?}");
    }
    let top_verification = requests.iter().find(|r| r.path == "/verify").expect("top-level cookie control");
    assert_eq!(top_verification.cookies, ["network_slot=top", "script_slot=top"]);
}

#[test]
fn desktop_protected_renderer_composites_vp9_and_av1_in_isolated_frames() {
    check_isolated_video(("vp9", 2), ("av1", 0), false);
}

#[cfg(all(windows, feature = "lab-h264"))]
#[test]
fn desktop_protected_renderer_composites_avc_file_and_mse_in_isolated_frames() {
    check_isolated_video(("avc-green", 1), ("avc-blue", 2), true);
}

#[test]
fn desktop_bench_routes_redirects_and_composites_the_remote_frame() {
    let (report, _, seen) = loopback(|port| {
        inspect_browser(12, |cmd, dir| {
            cmd.arg("ui-bench").arg(sites("$B/bench-start", port))
                .args(["--seconds", "25", "--size", "600x500",
                    "--until", "window.complete === true && window.answer === 'received'",
                    "--eval", "window.answer", "--shot"]).arg(dir.join("bench.png"));
        }, |dir| {
            let shot = image::open(dir.join("bench.png")).unwrap().to_rgb8();
            assert_eq!(shot.dimensions(), (600, 380));
            assert_eq!(shot.get_pixel(80, 60).0, [0x16, 0xc7, 0x84]);
            assert_ne!(shot.get_pixel(220, 60).0, [0x16, 0xc7, 0x84]);
        })
    });
    for line in ["mode: renderer process", "until: reached", "eval: 'received'", "isolated frames painted: 1/1"] {
        assert!(report.contains(line), "{report}");
    }
    for path in ["/bench-start", "/bench-owner", "/bench-peer"] {
        assert_eq!(seen.iter().filter(|r| r.path == path).count(), 1, "{seen:?}");
    }
}
