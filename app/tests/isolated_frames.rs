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
#[path = "support/frame_input.rs"]
mod frame_input;

fn sites(template: &str, port: u16) -> String {
    template.replace("$A", &format!("http://127.0.0.1:{port}"))
        .replace("$B", &format!("http://localhost:{port}"))
        .replace("$C", &format!("http://next.localhost:{port}"))
}

const CANVAS_PICTURE: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='10'><rect width='20' height='10'/></svg>";

const CANVAS_OWNER: &str = r#"<!doctype html><script>
const read = src => new Promise(done => {
    const img = new Image(); img.crossOrigin = 'anonymous';
    img.onerror = () => done('error');
    img.onload = () => {
        const c = document.createElement('canvas'); c.getContext('2d').drawImage(img, 0, 0);
        try { c.toDataURL(); done('read'); } catch (e) { done(e.name); }
    };
    img.src = src;
});
Promise.all([read('$B/canvas-granted.svg'), read('$B/canvas-refused.svg')]).then(a => window.answers = a.join('/'));
</script>"#;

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

// One document serves every depth of a nested chain. `c` lists the origin
// of each level ("A", "B" or "C"), `d` is this document's level. Every
// descendant posts a numbered run to each ancestor (parent, ..., top), plus
// one message with a mismatched targetOrigin and one with the exact origin.
// An ancestor acknowledges through event.source, checking the sender's
// origin and per-sender order. Reports bubble up through direct parents only.
const ANC_PAGE: &str = r#"<!doctype html><body>
<script>
var q = new URLSearchParams(location.search), chain = q.get('c'), d = +q.get('d'), N = 20;
var O = {A: '$A', B: '$B', C: '$C'};
function origin(i) { return O[chain[i]]; }
function anc(k) { var w = window; for (var i = 0; i < k; i++) w = w.parent; return w; }
var ok = 0, bad = 0, leak = 0, got = {}, lastAck = {}, reps = [], reported = false, f = null;
var want = d * (N + 1);
function report() {
    if (reported) return;
    reported = true;
    parent.postMessage('rep:' + JSON.stringify({d: d, ok: ok, bad: bad, leak: leak, want: want}), '*');
}
addEventListener('message', function(e) {
    var m = String(e.data), p = m.split(':');
    if (p[0] === 'm') {
        var sd = +p[1], idx = +p[2];
        var good = e.origin === origin(sd) && idx === (got[sd] === undefined ? 0 : got[sd] + 1)
            && !!e.source && typeof e.source.postMessage === 'function';
        got[sd] = idx;
        e.source.postMessage('a:' + d + ':' + sd + ':' + idx + ':' + (good ? 1 : 0), e.origin);
    } else if (p[0] === 'x') {
        e.source.postMessage('L:' + d, '*');
    } else if (p[0] === 'a') {
        var r = +p[1], same = +p[2] === d && +p[3] === (lastAck[r] === undefined ? 0 : lastAck[r] + 1);
        lastAck[r] = +p[3];
        if (same && p[4] === '1' && e.origin === origin(r) && e.source === anc(d - r)) ok++; else bad++;
        if (ok + bad >= want) report();
    } else if (p[0] === 'L') {
        leak++;
    } else if (p[0] === 'rep' && f && e.source === f.contentWindow) {
        if (d > 0) parent.postMessage(m, '*'); else reps.push(JSON.parse(m.slice(4)));
    }
});
function ancStatus() {
    if (reps.length < chain.length - 1) return 'waiting ' + reps.length;
    var failed = reps.filter(function(r) { return r.ok !== r.want || r.bad || r.leak; });
    return failed.length ? 'FAIL ' + JSON.stringify(reps) : 'ok';
}
if (d + 1 < chain.length) {
    f = document.createElement('iframe');
    f.width = 200; f.height = 60;
    f.src = origin(d + 1) + '/anc?c=' + chain + '&d=' + (d + 1);
    document.body.appendChild(f);
}
if (d > 0) {
    for (var k = 1; k <= d; k++) {
        var w = anc(k);
        for (var i = 0; i < N; i++) w.postMessage('m:' + d + ':' + i, '*');
        w.postMessage('x:' + d, 'http://127.0.0.9:9');
        w.postMessage('m:' + d + ':' + N, origin(d - k));
    }
    setTimeout(report, 12000);
}
</script>"#;

// A window message transfers two endpoints. The other ends already
// have queued data. Send a channel back inside a port message as well.
// The window message and the final reply carry payloads of several
// hundred KiB, like the encoded tokens embedded widgets exchange.
const CHANNEL_OWNER: &str = r#"<!doctype html><script>
    window.statusText = 'waiting';
    const log = [];
    window.namedContext = 'waiting';
    addEventListener('message', event => {
        if (event.origin !== '$B' || event.source !== frames[0] || event.ports.length !== 2 ||
                event.data.first !== event.ports[0] || event.data.second !== event.ports[1] ||
                event.data.pad !== 'p'.repeat(300000)) {
            window.statusText = 'invalid window event';
            return;
        }
        window.namedContext = event.data.name + '/' + event.data.matches;
        const [first, second] = event.ports;
        second.onmessage = e => {
            if (e.source === null && e.origin === '' && e.data === 'ready') first.postMessage('continue');
        };
        first.onmessage = e => {
            if (e.source !== null || e.origin !== '') return;
            if (e.data === 'begin') log.push('begin');
            if (e.data === 'continue') {
                const channel = new MessageChannel();
                channel.port1.onmessage = m => {
                    if (m.data.n === 42 && m.data.big === 'b'.repeat(1 << 20) && log.join() === 'begin') {
                        window.statusText = 'ok';
                        channel.port1.close(); first.close(); second.close();
                    }
                };
                first.postMessage({reply: channel.port2, n: 41}, [channel.port2]);
            }
        };
    });
</script><iframe name="replybox" src="$B/channel-child"></iframe>"#;

const CHANNEL_CHILD: &str = r#"<!doctype html><script>
    const a = new MessageChannel(), b = new MessageChannel();
    a.port1.onmessage = e => {
        if (e.data === 'continue') a.port1.postMessage(e.data);
        else if (e.ports.length === 1 && e.data.reply === e.ports[0]) {
            e.data.reply.postMessage({n: e.data.n + 1, big: 'b'.repeat(1 << 20)});
            e.data.reply.close();
        }
    };
    a.port1.postMessage('begin');
    let matches = false;
    try { matches = parent.frames[window.name] === window; } catch (_) {}
    parent.postMessage({name: window.name, matches, first:a.port2, second:b.port2, pad: 'p'.repeat(300000)}, '$A', [a.port2, b.port2]);
    b.port1.postMessage('ready');
</script>"#;

// A consent prompt like the AMP component's: a cross-origin frame in a
// fixed container at the top stacking level announces itself with a
// "consent-ui" message, then the owner reveals it and appends a dimming
// mask to the body one level below. The mask must stay under the frame.
const CONSENT_OWNER: &str = r#"<!doctype html>
<style>
html,body{margin:0;background:#2468ac;height:1200px}
#prompt{position:fixed;left:40px;top:40px;width:300px;height:200px;z-index:2147483647}
#prompt iframe{position:absolute;left:0;top:0;width:100%;height:100%;border:0;visibility:hidden}
.mask{position:fixed;left:0;top:0;width:100vw;height:100vh;background:#000;opacity:.2;z-index:2147483644}
</style>
<script>
window.consentState = 'waiting';
addEventListener('message', e => {
    const frame = document.querySelector('#prompt iframe');
    if (e.origin !== '$B' || e.source !== frame.contentWindow || !e.data || e.data.type !== 'consent-ui') return;
    if (e.data.action !== 'ready') { window.consentState = 'unexpected ' + e.data.action; return; }
    frame.style.visibility = 'visible';
    const mask = document.createElement('div');
    mask.className = 'mask';
    document.body.appendChild(mask);
    window.consentState = getComputedStyle(mask).zIndex === '2147483644' ? 'shown' : 'z ' + getComputedStyle(mask).zIndex;
});
</script>
<body><div id="prompt"><iframe src="$B/consent-ui"></iframe></div>"#;

const CONSENT_UI: &str = r#"<!doctype html>
<style>html,body{margin:0;background:#fff}
#backdrop{position:fixed;left:0;top:0;right:0;bottom:0;background:rgba(255,255,255,.8);display:flex}
#dialog{margin:auto;width:200px;height:100px;background:#33aa33}</style>
<body><div id="backdrop"><div id="dialog"></div></div>
<script>parent.postMessage({type: 'consent-ui', action: 'ready', initialHeight: '60vh'}, '*');</script>"#;

// Owner layers over a cross-origin frame: the owner renderer paints the
// frame's box with a marker, so a translucent dimmer, an opacity group or a
// rounded clip over it changes the marker. The browser composes the frame
// through a matte it gets from the owner. Every page lays out the same
// 300x200 box at (40, 40) over a #2468ac background.
fn matte_owner(style: &str, markup: &str) -> String {
    format!(r#"<!doctype html>
<style>html,body{{margin:0;background:#2468ac;height:1200px}}
#box{{position:absolute;left:40px;top:40px;width:300px;height:200px}}
#box iframe{{display:block;width:300px;height:200px;border:0}}
.dim{{position:fixed;left:40px;top:40px;width:300px;height:200px}}
{style}</style>
<script>
window.childClicks = 0;
window.ownerClicks = 0;
addEventListener('message', e => {{ if (e.origin === '$B' && e.data === 'clicked') window.childClicks++; }});
</script>
<body>{markup}"#)
}

const MATTE_CHILD: &str = r#"<!doctype html><style>html,body{margin:0;background:#fff;height:100%}</style>
<body onclick="parent.postMessage('clicked','$A')">"#;

const MATTE_MIDDLE: &str = r#"<!doctype html><style>html,body{margin:0;background:#fff;height:100%}</style>
<body><iframe src="$A/matte-leaf" style="position:absolute;left:20px;top:20px;width:100px;height:100px;border:0"></iframe>"#;

// Left half red, right half blue; a click reports where it landed in the frame, in 5 px steps.
const WARP_CHILD: &str = r#"<!doctype html><style>html,body{margin:0;height:100%}
#l,#r{position:absolute;top:0;bottom:0;width:50%}#l{left:0;background:#cc2222}#r{right:0;background:#2222cc}</style>
<body onclick="parent.postMessage('at:'+Math.round(event.clientX/5)+','+Math.round(event.clientY/5),'$A')"><div id="l"></div><div id="r"></div>"#;
// A same-origin (local) middle document whose own child is cross-origin: the
// cross-origin frame is painted inside the middle document's raster.
const MATTE_LOCAL_MIDDLE: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<script>addEventListener('message', e => { if (e.origin === '$B' && e.data === 'clicked') parent.childClicks++; });</script>
<body><iframe src="$B/matte-child" style="position:absolute;left:20px;top:20px;width:200px;height:100px;border:0"></iframe>"#;

const LATE_OWNER: &str = r#"<!doctype html><title>late</title>
<script src="/late-first"></script>
<script>note('inline'); document.write('<script>note("written")<\/script>'); note('after');
addEventListener('load', () => note('load'));</script>
<script type="module">note('module');</script>
<script defer src="/late-script?deferred"></script>
<script type="module" src="/late-script?modulefile"></script>
<script async src="/late-script?async"></script>
<body onclick="note('click')"><iframe src="/late-parent"></iframe><iframe src="/late-top"></iframe><iframe src="/late-element"></iframe>
<script>note('last');</script>"#;
// A green leaf two or more documents down: it reports clicks and wheel steps
// to the top page. It can scroll, so a wheel step stays with it.
const DEEP_LEAF: &str = r#"<!doctype html><style>html,body{margin:0;background:#33bb33}body{height:900px}</style>
<body onclick="top.postMessage('leaf:'+Math.round(event.clientX/5)+','+Math.round(event.clientY/5),'*')">
<script>addEventListener('scroll', () => top.postMessage('at-y:' + Math.round(scrollY), '*'));</script>"#;
// Same-origin documents between the page and the cross-origin leaf.
const DEEP_ONE: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$A/deep-two" style="position:absolute;left:10px;top:10px;width:260px;height:160px;border:0"></iframe>"#;
const DEEP_TWO: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$B/deep-leaf" style="position:absolute;left:10px;top:10px;width:200px;height:100px;border:0"></iframe>"#;
// A cross-origin middle document with a child of a third origin.
const CHAIN_MIDDLE: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$C/deep-leaf" style="position:absolute;left:20px;top:20px;width:200px;height:100px;border:0"></iframe>"#;

fn chain_owner(style: &str, src: &str) -> String {
    matte_owner(style, &format!(r#"<div id="box"><iframe src="{src}"></iframe></div><div class="dim"></div>
<script>window.seen = []; addEventListener('message', e => {{ if (typeof e.data === 'string' && e.data !== 'clicked') window.seen.push(e.data); }});</script>"#))
}

// Left half red, right half blue; a click tells the top page where it landed.
const SPLIT_LEAF: &str = r#"<!doctype html><style>html,body{margin:0;height:100%}
#l,#r{position:absolute;top:0;bottom:0;width:50%}#l{left:0;background:#cc2222}#r{right:0;background:#2222cc}</style>
<body onclick="top.postMessage('at:'+Math.round(event.clientX/5)+','+Math.round(event.clientY/5),'*')"><div id="l"></div><div id="r"></div>"#;
const TURNED_MIDDLE: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$B/split-leaf" style="position:absolute;left:50px;top:50px;width:200px;height:100px;border:0"></iframe>"#;
// Three cross-origin documents in a row, the middle ones with a frame each.
const CHAIN_TWO: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$C/chain-three" style="position:absolute;left:10px;top:10px;width:260px;height:160px;border:0"></iframe>"#;
const CHAIN_THREE: &str = r#"<!doctype html><style>html,body{margin:0;background:#ffcc00;height:100%}</style>
<body><iframe src="$B/deep-leaf" style="position:absolute;left:10px;top:10px;width:200px;height:100px;border:0"></iframe>"#;

const MATTE_LEAF: &str = r#"<!doctype html><style>html,body{margin:0;background:#33bb33;height:100%}</style><body>"#;

/// Lines of one CSS px.
const ZOOM_CHILD: &str = "<!doctype html><style>body{margin:0;height:2000px;background:repeating-linear-gradient(90deg,#f00 0 1px,#0f0 1px 2px)}</style>";

fn matte_page(path: &str) -> Option<String> {
    let frame = r#"<div id="box"><iframe src="$B/matte-child"></iframe></div>"#;
    Some(match path {
        "/matte-dim" => matte_owner(".dim{background:rgba(0,0,0,.2)}", &format!(r#"{frame}<div class="dim"></div>"#)),
        "/matte-opacity" => matte_owner("#box{opacity:.5}", frame),
        "/matte-round" => matte_owner("#box{border-radius:60px;overflow:hidden}", frame),
        "/matte-part" => matte_owner(".dim{width:150px;background:rgba(0,0,0,.2)}", &format!(r#"{frame}<div class="dim"></div>"#)),
        "/matte-nested" => matte_owner(".dim{background:rgba(0,0,0,.2)}", &format!(r#"<div id="box"><iframe src="$B/matte-middle"></iframe></div><div class="dim"></div>"#)),
        "/matte-pass" => matte_owner(".dim{background:rgba(0,0,0,.2);pointer-events:none}", &format!(r#"{frame}<div class="dim" onclick="window.ownerClicks++"></div>"#)),
        "/matte-block" => matte_owner(".dim{background:rgba(0,0,0,.2);pointer-events:auto}", &format!(r#"{frame}<div class="dim" onclick="window.ownerClicks++"></div>"#)),
        "/warp-rotate" => matte_owner("#box{transform:rotate(90deg)}", &format!(r#"{}<script>window.lastAt='';addEventListener('message',e=>{{if(typeof e.data==='string'&&e.data.startsWith('at:'))window.lastAt=e.data.slice(3)}})</script>"#, frame.replace("matte-child", "warp-child"))),
        "/warp-scale" => matte_owner("#box{transform:scale(1.5);transform-origin:0 0}", &format!(r#"{}<script>window.lastAt='';addEventListener('message',e=>{{if(typeof e.data==='string'&&e.data.startsWith('at:'))window.lastAt=e.data.slice(3)}})</script>"#, frame.replace("matte-child", "warp-child"))),
        "/warp-child" => WARP_CHILD.into(),
        "/matte-local" => matte_owner(".dim{background:rgba(0,0,0,.2)}", r#"<div id="box"><iframe src="$A/matte-local-middle"></iframe></div><div class="dim"></div>"#),
        "/matte-local-pass" => matte_owner(".dim{background:rgba(0,0,0,.2);pointer-events:none}", r#"<div id="box"><iframe src="$A/matte-local-middle"></iframe></div><div class="dim" onclick="window.ownerClicks++"></div>"#),
        "/matte-local-block" => matte_owner(".dim{background:rgba(0,0,0,.2);pointer-events:auto}", r#"<div id="box"><iframe src="$A/matte-local-middle"></iframe></div><div class="dim" onclick="window.ownerClicks++"></div>"#),
        "/matte-local-middle" => MATTE_LOCAL_MIDDLE.into(),
        "/matte-child" => MATTE_CHILD.into(),
        "/zoom-lines" => matte_owner("", &frame.replace("matte-child", "zoom-child")),
        "/zoom-child" => ZOOM_CHILD.into(),
        "/matte-middle" => MATTE_MIDDLE.into(),
        "/deep-owner" => chain_owner(".dim{background:rgba(0,0,0,.2);pointer-events:none}", "$A/deep-one"),
        "/deep-one" => DEEP_ONE.into(),
        "/deep-two" => DEEP_TWO.into(),
        "/deep-leaf" => DEEP_LEAF.into(),
        "/chain-straight" => chain_owner(".dim{display:none}", "$B/chain-middle"),
        "/chain-turned" => chain_owner(".dim{display:none}#box{transform:rotate(30deg) scale(.5)}", "$B/chain-middle"),
        "/chain-middle" => CHAIN_MIDDLE.into(),
        "/chain3-owner" => chain_owner(".dim{background:rgba(0,0,0,.2);pointer-events:none}", "$B/chain-two"),
        "/chain-two" => CHAIN_TWO.into(),
        "/chain-three" => CHAIN_THREE.into(),
        "/turned-local" => chain_owner(".dim{display:none}#box{transform:rotate(90deg)}", "$A/turned-middle"),
        "/turned-middle" => TURNED_MIDDLE.into(),
        "/split-leaf" => SPLIT_LEAF.into(),
        "/matte-leaf" => MATTE_LEAF.into(),
        _ => return None,
    })
}

// Named peer frames share an origin, with a different origin for the
// embedder. The second frame posts during its very first script.
const PEER_OWNER: &str = r#"<!doctype html><script>
    window.peerStatus = 'pending';
    addEventListener('message', e => {
        if (e.origin !== '$B') return;
        if (e.data === 'ready' && e.source === frames[0] && frames.length === 1) {
            const f = document.createElement('iframe');
            f.name = 'output';
            f.src = '$B/peer-output';
            document.body.appendChild(f);
        } else if (e.source === frames[1] && e.data === 'done') {
            window.peerStatus = 'ok';
        } else window.peerStatus = String(e.data);
    });
</script><body><iframe name="input" src="$B/peer-input"></iframe>"#;

const PEER_INPUT: &str = r#"<!doctype html><script>
    addEventListener('message', e => {
        if (e.origin !== '$B' || e.source !== parent.frames['output'] || e.ports.length !== 1) return;
        const port = e.ports[0];
        port.onmessage = m => { if (m.data === 41) port.postMessage(m.data + 1); };
        e.source.postMessage('connected', e.origin);
    });
    parent.postMessage('ready', '$A');
</script>"#;

const PEER_OUTPUT: &str = r#"<!doctype html><script>
    try {
        const input = parent.frames['input'];
        if (!input || input === window || input.parent !== parent) throw Error('identity');
        const channel = new MessageChannel();
        addEventListener('message', e => {
            if (e.origin === '$B' && e.source === input && e.data === 'connected') channel.port1.postMessage(41);
        });
        channel.port1.onmessage = e => {
            if (e.data === 42) parent.postMessage('done', '$A');
            channel.port1.close();
        };
        input.postMessage('start', '$B', [channel.port2]);
    } catch (e) { parent.postMessage(e.name, '$A'); }
</script>"#;

/// (chain, remote frames when every cross-site frame has its own process)
const ANC_CHAINS: [(&str, usize); 6] = [("ABA", 2), ("ABC", 2), ("AAB", 1), ("ABCA", 3), ("AABA", 2), ("AABC", 2)];

fn anc_script(isolated: bool) -> String {
    let mut script = String::new();
    for (chain, frames) in ANC_CHAINS {
        script += &format!("open $A/anc?c={chain}&d=0\nwait-load 20\n");
        if isolated { script += &format!("expect-frames {frames} 20\n"); }
        script += "wait-eval ancStatus() ok\n";
    }
    script
}

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    host: String,
    cookies: Vec<String>,
    range: Option<String>,
    referer: Option<String>,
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
    let mut record = Request { method, path: path.into(), host: String::new(), cookies: Vec::new(), range: None, referer: None };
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
        } else if name.eq_ignore_ascii_case("referer") {
            record.referer = Some(value.trim().to_owned());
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
        "/ref-owner" => REFERRER_OWNER.replace("$B", &format!("http://localhost:{port}")),
        "/ref-tab-owner" => format!(r#"<!doctype html><body style="margin:0">
            <iframe src="http://localhost:{port}/ref-tabframe" style="position:absolute;left:0;top:0;width:400px;height:300px;border:0"></iframe>"#),
        "/ref-tabframe" => format!(r#"<!doctype html><body style="margin:0">
            <a target=_blank href="http://localhost:{port}/ref-tab-1" style="display:block;height:30px">no policy</a>
            <a target=_blank href="http://localhost:{port}/ref-tab-2" rel=noreferrer style="display:block;height:30px">noreferrer</a>
            <script>history.pushState(null, '', '/ref-tabframe-pushed')</script>"#),
        p if p.starts_with("/ref-top?") => {
            let kind = &p[9..];
            let rel = if kind.ends_with("noref") { "rel=noreferrer" } else { "" };
            format!(r#"<!doctype html><body style="margin:0"><a href="/ref-top-hit-{kind}" {rel} style="display:block;height:30px">go</a>
                <form action="/ref-top-hit-{kind}" method=post {rel} style="margin:0"><button style="display:block;height:30px;width:200px">send</button></form>
                <script>history.pushState(null, '', '/ref-top-pushed?{kind}')</script>"#)
        }
        p if p.starts_with("/ref-top-hit-") => "<!doctype html><p>hit".into(),
        "/ref-blank" => "<!doctype html><p>blank".into(),
        p if p.starts_with("/plain") => r#"<!doctype html><title>plain</title><a id=far href="$B/plain?far=%20%C3%A9&r='x'#part">far</a>
            <script>window.loads = 0; window.got = ''; addEventListener('message', e => { got += e.origin.split(':')[1] + '=' + e.data + ';'; });
            function frame(set) { var f = document.createElement('iframe'); f.onload = () => loads++; set(f); document.body.append(f); }</script>"#.into(),
        "/opaque-opener" => {
            headers = "Content-Security-Policy: sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox\r\n";
            "<!doctype html><p>opener".into()
        }
        p if p.starts_with("/ref-self?") => format!(r#"<!doctype html><a id=a href="http://127.0.0.1:{port}/ref-hit-{n}" {attr}>x</a>
            <script>history.pushState(null, '', '/ref-self-pushed?{n}'); a.click()</script>"#,
            n = &p[10..], attr = if p.ends_with('7') { "referrerpolicy=unsafe-url" } else { "rel=noreferrer" }),
        p if p.starts_with("/ref-hit-") => "<!doctype html><script>top.postMessage(location.pathname, '*')</script>".into(),
        "/random-owner" => format!("{RANDOM_PROBE}{RANDOM_OWNER}"),
        "/timing-owner" => format!(r#"<!doctype html>{TIMING_REPORT}<script>
            addEventListener('message', e => {{ window.child = e.data; }});
            </script><img src="/timing-own.svg"><img src="/timing-hop"><iframe src="$B/timing-peer"></iframe>"#),
        "/timing-peer" => format!(r#"<!doctype html>{TIMING_REPORT}<img src="/timing-peer.svg"><script>
            addEventListener('load', () => parent.postMessage(report(), '$A'));</script>"#),
        "/timing-own.svg" | "/timing-peer.svg" | "/timing-end.svg" => {
            content_type = "Content-Type: image/svg+xml\r\n";
            headers = "Timing-Allow-Origin: *\r\n";
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#.into()
        }
        "/timing-hop" => {
            status = "302 Found";
            headers = "Location: $B/timing-back\r\nTiming-Allow-Origin: *\r\n";
            String::new()
        }
        "/timing-back" => {
            status = "302 Found";
            headers = "Location: $A/timing-end.svg\r\nTiming-Allow-Origin: *\r\n";
            String::new()
        }
        "/random-peer" => format!("{RANDOM_PROBE}<body>peer<script>parent.postMessage(window.randomStatus, '$A');</script>"),
        // The document asks its owner for room, as embedded comments do.
        "/grows-owner" | "/tall-owner" => format!(r#"<!doctype html><style>html{{background:#2468ac}}body{{margin:0}}iframe{{display:block;border:0;width:300px;height:{}px}}</style>
            <script>window.seen = {{}}; addEventListener('message', e => {{ if (e.data.height) document.querySelector('iframe').style.height = e.data.height + 'px'; else Object.assign(seen, e.data); }});</script>
            <iframe src="$B/{}"></iframe>"#, if path == "/tall-owner" { 14000 } else { 150 }, if path == "/tall-owner" { "tall-peer" } else { "grows-peer" }),
        "/grows-peer" | "/tall-peer" => format!(r#"<!doctype html><style>body{{margin:0;background:#16c784}}p{{margin:0;height:14000px}}</style><p></p><script>
            const tell = what => parent.postMessage(what, '$A');
            addEventListener('resize', () => tell({{ inner: innerHeight }}));
            addEventListener('click', e => tell({{ click: Math.round(e.clientX) + ',' + Math.round(e.clientY) }}));
            tell({{ loads: String(performance.now()), inner: innerHeight }});
            {}</script>"#, if path == "/grows-peer" { "tell({ height: 14000 });" } else { "" }),
        "/dense-owner" => r#"<!doctype html><style>
            body{margin:0}iframe{position:fixed;inset:0;border:0;width:100vw;height:100vh}
            #front{position:fixed;inset:10px auto auto 10px;width:50px;height:40px;background:#a73470}
            </style><script>
            window.addEventListener('message', e => {
                if (e.origin === '$B' && e.source === document.getElementById('peer').contentWindow)
                    window.answer = e.data;
            });
            </script><iframe id="peer" src="$B/dense-peer"></iframe><div id="front"></div>"#.into(),
        "/dense-peer" => r#"<!doctype html><style>
            body{margin:0;background:#16c784}div{position:fixed;bottom:0;right:0;width:100px;height:80px;background:#1754b2}
            </style><div></div><script>
            parent.postMessage([innerWidth,innerHeight,devicePixelRatio].join(','),'$A');
            </script>"#.into(),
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
        p if matte_page(p).is_some() => matte_page(p).unwrap(),
        p if frame_input::page(p).is_some() => frame_input::page(p).unwrap(),
        "/consent-owner" => CONSENT_OWNER.into(),
        "/consent-ui" => CONSENT_UI.into(),
        "/channel-owner" => CHANNEL_OWNER.into(),
        "/types-owner" => TYPES_OWNER.into(),
        "/types-child" => TYPES_CHILD.into(),
        "/module-owner" => MODULE_OWNER.into(),
        "/module-middle" => MODULE_MIDDLE.into(),
        "/module-leaf" => MODULE_LEAF.into(),
        "/clone-types.js" => {
            content_type = "Content-Type: text/javascript\r\n";
            CLONE_TYPES.into()
        }
        "/tamper-owner" => TAMPER_OWNER.into(),
        "/tamper-child" => TAMPER_CHILD.into(),
        "/realm-tamper.js" => {
            content_type = "Content-Type: text/javascript\r\n";
            TAMPER_SCRIPT.into()
        }
        "/frame-calls" => FRAME_CALLS.into(),
        "/channel-child" => CHANNEL_CHILD.into(),
        "/peer-owner" => PEER_OWNER.into(),
        // Scripts of every kind, all slow, around frames that reach this page
        // before the deferred ones arrive, but not before those ahead of them ran.
        "/late-owner" => LATE_OWNER.into(),
        "/late-first" => {
            content_type = "Content-Type: text/javascript\r\n";
            thread::sleep(Duration::from_millis(1500));
            "window.ran = window.ran || []; function note(what) { ran.push(what); } note('first');".into()
        }
        "/late-parent" => "<!doctype html><script>parent.early = (parent.early || '') + 'p' + typeof parent.ran;</script>".into(),
        "/late-top" => "<!doctype html><script>top.early = (top.early || '') + 't' + top.document.title;</script>".into(),
        "/late-element" => "<!doctype html><script>var w = frameElement.ownerDocument.defaultView; w.early = (w.early || '') + 'e' + w.document.readyState;</script>".into(),
        "/late-start" => "<!doctype html><script>reached = 0; addEventListener('message', () => reached++);</script>start".into(),
        "/late-popup" => "<!doctype html><script>setInterval(() => opener.postMessage('hello', '*'), 20);</script>popup".into(),
        _ if path.starts_with("/late-script?") => {
            content_type = "Content-Type: text/javascript\r\n";
            // (Later than the first: the frames run in between.)
            thread::sleep(Duration::from_millis(3500));
            match path.rsplit('?').next().unwrap() {
                "async" => "window.asyncRan = (window.asyncRan || 0) + 1;".into(),
                kind => format!("note('{kind}');"),
            }
        }
        "/peer-input" => PEER_INPUT.into(),
        "/peer-output" => PEER_OUTPUT.into(),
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
        p if p.starts_with("/anc?") => ANC_PAGE.into(),
        // A loader that waits for stylesheet load events: a capture listener
        // on the document (installed first) and listeners added by a
        // deferred script.
        "/sheet-wait" => r#"<!doctype html><head><script>
            window.sheetLoads = [];
            document.addEventListener('load', function(e) { if (e.target.id) window.sheetLoads.push('capture:' + e.target.id); }, true);
            </script><link id="sheet" rel="stylesheet" href="/sheet-wait.css"><script defer src="/sheet-wait.js"></script></head><body>x</body>"#.into(),
        "/sheet-wait.css" => {
            content_type = "Content-Type: text/css\r\n";
            "body { color: black }".into()
        }
        "/sheet-wait.js" => {
            content_type = "Content-Type: text/javascript\r\n";
            "window.sheetLoads.push('deferred'); window.sheetState = document.getElementById('sheet').sheet ? 'sheet' : 'none';".into()
        }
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
        path if path.starts_with("/fs-") => fullscreen_route(path).unwrap(),
        path if path.starts_with("/policy-") => {
            let (extra, body) = policy_route(path).unwrap();
            headers = extra;
            body
        }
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
        "/canvas-owner" => CANVAS_OWNER.into(),
        // Another origin's picture, with and without CORS approval.
        "/canvas-granted.svg" => {
            content_type = "Content-Type: image/svg+xml\r\n";
            headers = "Access-Control-Allow-Origin: $A\r\n";
            CANVAS_PICTURE.into()
        }
        // Refused the first time it is asked for, approved after that.
        "/canvas-refused.svg" => {
            if seen.lock().unwrap().iter().filter(|r| r.path == path).count() > 1 { headers = "Access-Control-Allow-Origin: $A\r\n"; }
            content_type = "Content-Type: image/svg+xml\r\n";
            CANVAS_PICTURE.into()
        }
        _ => {
            status = "404 Not Found";
            String::new()
        }
    };
    let (body, headers) = (sites(&body, port), sites(headers, port));
    write!(stream, "HTTP/1.1 {status}\r\n{content_type}Cache-Control: no-store\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

/// Tells the top which features it may use, under the path's name.
const POLICY_PROBE: &str = r#"<!doctype html><body><script>
var may = ['camera', 'autoplay', 'fullscreen', 'microphone'].filter(f => document.permissionsPolicy.allowsFeature(f));
top.postMessage(location.pathname.slice('/policy-'.length) + ':' + may.join('+'), '*');
</script>"#;

const POLICY_OWNER: &str = r#"<!doctype html><script>
window.reports = [];
addEventListener('message', e => {
    reports.push(e.data);
    // Only once its report is in may the frame leave.
    if (e.data.startsWith('move:')) e.source.postMessage('go', '*');
});
</script><body>"#;

fn policy_route(path: &str) -> Option<(&'static str, String)> {
    let probe = |extra: &str| Some(("", format!("{POLICY_PROBE}{extra}")));
    match path.strip_prefix("/policy-")? {
        "owner" => Some(("", format!(r#"{POLICY_OWNER}
            <iframe allow="camera; autoplay" allowfullscreen src="$B/policy-yes"></iframe>
            <iframe src="$B/policy-no"></iframe>
            <iframe id="move" allow="camera; microphone" src="$B/policy-move"></iframe>
            <iframe allow="camera *; fullscreen *" src="$B/policy-mid"></iframe>"#))),
        // The owner's own header turns a delegated feature off.
        "disabled" => Some(("Permissions-Policy: camera=()\r\n", format!(r#"{POLICY_OWNER}
            <iframe allow="camera; autoplay" src="$B/policy-header"></iframe>"#))),
        "move" => probe("<script>addEventListener('message', () => { location.href = '$C/policy-moved'; });</script>"),
        "mid" => probe(r#"<iframe allow="camera; autoplay; microphone" src="$C/policy-leaf"></iframe><iframe src="$C/policy-bare"></iframe>"#),
        _ => probe(""),
    }
}

/// Tells the server when this page stood still for nearly as long as a
/// click's activation or the browser's wait for an owner lasts (both 5 s).
const STALL_PROBE: &str = r#"<script>
var beat = performance.now();
setInterval(() => {
    var now = performance.now();
    if (now - beat > 4000) fetch('/fs-stalled-' + Math.round(now - beat)).catch(() => {});
    beat = now;
}, 100);
</script>"#;

/// The pauses the pages of the fullscreen test reported, in milliseconds.
static STALLS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// A framed player: a click asks for fullscreen. Tells the top whether it is
/// fullscreen, how wide it is, and when it is refused.
const PLAYER: &str = r#"<!doctype html><body style="margin:0"><button style="display:block;width:300px;height:150px">play</button><script>
var name = location.pathname.slice('/fs-'.length);
var tell = (what, value) => top.postMessage([name, what, String(value)], '*');
document.querySelector('button').addEventListener('click', () => document.documentElement.requestFullscreen().catch(() => {}));
document.addEventListener('fullscreenchange', () => tell('full', document.fullscreenElement !== null));
document.addEventListener('fullscreenerror', () => tell('refused', true));
addEventListener('resize', () => tell('width', innerWidth));
addEventListener('message', e => { if (e.data === 'move') location.href = '$C/fs-next'; });
tell('ready', true);
</script>"#;

const PLAYER_OWNER: &str = r#"<!doctype html><style>body{margin:0}iframe{display:block;width:300px;height:150px;border:0}</style>
<script>
window.seen = {};
addEventListener('message', e => { seen[e.data[0] + '.' + e.data[1]] = e.data[2]; });
window.full = () => document.fullscreenElement ? document.fullscreenElement.id : 'none';
</script><body>"#;

fn fullscreen_route(path: &str) -> Option<String> {
    let page = path.strip_prefix("/fs-")?;
    if let Some(pause) = page.strip_prefix("stalled-") {
        STALLS.lock().unwrap().push(pause.parse().ok()?);
        return Some(String::new());
    }
    Some(match page {
        "owner" => format!(r#"{PLAYER_OWNER}<iframe id="granted" allow="autoplay; fullscreen" allowfullscreen src="$B/fs-granted"></iframe>
            <iframe id="denied" src="$B/fs-denied"></iframe>{STALL_PROBE}"#),
        "busy-owner" => format!(r#"{PLAYER_OWNER}<iframe id="player" allowfullscreen src="$B/fs-busy"></iframe>
            <script>
            window.misses = 0;
            document.addEventListener('pointerdown', () => ++window.misses);
            document.addEventListener('fullscreenchange', () => {{
                if (document.fullscreenElement) return;
                const end = Date.now() + 150;
                while (Date.now() < end) {{}}
                window.finishedExit = true;
                document.getElementById('player').contentWindow.postMessage('left', '*');
            }});
            </script>"#),
        "busy" => format!(r#"{PLAYER}<script>
            let presses = 0, left = false, waiting = false;
            document.addEventListener('pointerdown', () => tell('press', ++presses + '/' + innerWidth));
            // The second press enters again once the owner has heard of the exit.
            document.addEventListener('click', e => {{
                if (presses < 2 || left) return;
                e.stopPropagation();
                waiting = true;
            }}, true);
            addEventListener('message', e => {{
                if (e.data !== 'left') return;
                left = true;
                if (waiting) document.documentElement.requestFullscreen().catch(() => {{}});
            }});
            </script>"#),
        "nested" => format!(r#"{PLAYER_OWNER}<iframe id="mid" allowfullscreen src="$B/fs-mid"></iframe>{STALL_PROBE}"#),
        "mid" => r#"<!doctype html><body style="margin:0"><iframe allowfullscreen style="border:0;width:300px;height:150px" src="$C/fs-leaf"></iframe>"#.into(),
        _ => format!("{PLAYER}{STALL_PROBE}"),
    })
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
    inspect_browser_with("1", limit, configure, inspect)
}

fn inspect_browser_with(multiprocess: &str, limit: usize, configure: impl FnOnce(&mut Command, &Path), inspect: impl FnOnce(&Path)) -> String {
    let dir = scratch_dir("isolated-frames");
    let (out, err) = (dir.0.join("stdout"), dir.0.join("stderr"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_rabbithole"));
    command.env_remove("RH_H264_LAB");
    configure(&mut command, &dir.0);
    let child = command
        .env("RH_MULTIPROCESS", multiprocess)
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

/// A page built before its scripts arrive must not fire the `load` of its
/// stylesheet links before the page's scripts can listen: a loader that waits
/// for those events (a capture listener on the document) never started.
#[test]
fn stylesheet_link_load_waits_for_the_page_scripts() {
    let script = r#"open $A/sheet-wait
wait-load 20
wait-eval window.sheetState sheet
wait-eval window.sheetLoads.indexOf('capture:sheet') >= 0 true
expect-eval window.sheetLoads.indexOf('deferred') >= 0 true"#;
    loopback_session(script, 12, |_| {});
}

/// Whoever asks for a page's realm first, a same-origin frame or a popup, the
/// page's own scripts still run, once and in order.
fn check_late_scripts(multiprocess: &str, steps: &str) {
    // `async` runs whenever it arrives.
    let order = "wait-eval String(window.ran) first,inline,written,after,last,module,deferred,modulefile,load\nwait-eval window.asyncRan 1";
    let script = steps.replace("$ORDER", order);
    loopback(|port| {
        let report = inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let file = dir.join("script");
            fs::write(&file, sites(&script, port)).unwrap();
            cmd.arg("ui-session").arg(file).arg("--shots").arg(dir);
        }, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
        report
    });
}

const LATE_FRAMES: &str = "open $A/late-owner
wait-load 20
$ORDER
expect-eval early.includes('pobject')&&early.includes('tlate')&&early.includes('eloading') true
expect-eval early.length 20
eval document.body.click();true
wait-eval ran.at(-1) click
eval var f=document.createElement('iframe');f.src='/late-element';document.body.append(f);true
wait-eval early.length 29
expect-eval early.endsWith('ecomplete') true
expect-eval ran.length 10";

#[test]
fn frames_reaching_their_parent_early_leave_its_scripts_to_run() {
    check_late_scripts("1", LATE_FRAMES);
}

#[test]
fn local_frames_reaching_their_parent_early_leave_its_scripts_to_run() {
    check_late_scripts("0", LATE_FRAMES);
}

const LATE_OPENER: &str = "open $A/late-start
wait-load 20
press
eval typeof window.open('/late-popup')
wait 2
expect-tabs 2
tab 0
wait-eval reached>0 true
eval location.href='/late-owner';true
wait 1
$ORDER";

#[test]
fn a_popup_reaching_its_opener_early_leaves_its_scripts_to_run() {
    check_late_scripts("1", LATE_OPENER);
}

#[test]
fn a_local_popup_reaching_its_opener_early_leaves_its_scripts_to_run() {
    check_late_scripts("0", LATE_OPENER);
}

/// What pages do every day passes the checks between processes: none of it is
/// refused.
fn ordinary_session(script: &str) {
    loopback_session(script, 12, |dir| {
        let errors = fs::read_to_string(dir.join("stderr")).unwrap();
        assert!(!errors.contains("refused"), "{errors}");
    });
}

#[test]
fn desktop_ordinary_navigation_is_never_refused() {
    ordinary_session("open $A/plain?q=%20%C3%A9&r='x'#part
wait-load 20
expect-url $A/plain?q=%20%C3%A9&r=%27x%27#part
eval location.hash='other part';true
expect-eval location.hash #other%20part
expect-url #other%20part
eval history.pushState(null,'','?pushed=[1]|2');true
expect-eval 1 1
expect-url $A/plain?pushed=[1]|2
eval document.getElementById('far').click();true
wait 1
wait-load 20
expect-url $B/plain?far=%20%C3%A9&r=%27x%27#part
expect-process-key http://localhost
back
wait-load 20
expect-url $A/plain?pushed=[1]|2
expect-process-key http://127.0.0.1
forward
wait-load 20
expect-url $B/plain?far
reload
wait-load 20
expect-url $B/plain?far
open $B/redirect
wait-load 20
expect-url $A/landing
open about:home
wait-load 20
expect-process-key internal:
back
wait-load 20
expect-url $A/landing
open $A/plain
wait-load 20
eval location.href='data:text/csv,a%2Cb';true
expect-url data:text/csv,a%2Cb
wait-load 20
back
wait-load 20
expect-url $A/plain");
}

#[test]
fn desktop_ordinary_frames_are_never_refused() {
    ordinary_session("open $A/plain
wait-load 20
eval frame(f=>{});true
eval frame(f=>{f.src='about:blank'});true
eval frame(f=>{f.srcdoc='<p>in'});true
eval frame(f=>{f.src=URL.createObjectURL(new Blob(['<p>made'],{type:'text/html'}))});true
eval frame(f=>{f.src='data:text/html,<p>a%20b'});true
eval frame(f=>{f.src='/plain?own'});true
eval frame(f=>{f.src='$B/plain?other=%20#part'});true
wait-eval loads 7
eval frames[6].postMessage('hello','$B');true
eval frames[5].postMessage('hello','*');true
wait-eval frames[5].got //127.0.0.1=hello;
expect-eval got.length 0");
}

/// A window that starts blank, goes to another site, talks with its opener,
/// comes back and closes, as those for signing in do.
#[test]
fn desktop_ordinary_windows_are_never_refused() {
    ordinary_session("open $A/plain
wait-load 20
press
eval window.w=window.open('','w','width=400,height=300');typeof w
wait-load 20
expect-tabs 2
tab 1
expect-eval document.URL+self.origin about:blank$A
tab 0
eval w.location='$B/plain?pop';w.postMessage('first','$B');true
tab 1
wait-eval window.got //127.0.0.1=first;
expect-url $B/plain?pop
expect-process-key http://localhost
eval opener.postMessage('token','$A');true
tab 0
wait-eval got //localhost=token;
eval w.postMessage('answer','$B');true
tab 1
wait-eval got.split(';')[1] //127.0.0.1=answer
eval location.href='$A/plain?back';true
wait 1
wait-load 20
expect-url $A/plain?back
eval opener.postMessage('done',location.origin);true
tab 0
wait-eval got.split(';')[1] //127.0.0.1=done
eval w.location='about:blank';true
tab 1
wait-eval document.URL about:blank
expect-eval self.origin $A
expect-process-key http://127.0.0.1
eval setTimeout(close,300);true
wait-tabs 1
expect-eval w.closed true");
}

/// A page that sends its window to a blank document stays what it is. The
/// user's own blank page is one of the browser's, whatever was there before.
#[test]
fn desktop_a_page_that_leaves_for_a_blank_document_keeps_its_process() {
    let script = "open $A/ref-blank
wait-load 20
expect-process-key http://127.0.0.1
eval location.href='about:blank';true
wait 1
wait-load 20
expect-eval document.URL about:blank
expect-eval self.origin $A
expect-process-key http://127.0.0.1
open $B/ref-blank
wait-load 20
expect-process-key http://localhost
open about:blank
wait-load 20
expect-eval self.origin null
expect-process-key internal:";
    loopback_session(script, 12, |_| {});
}

/// A blank document takes the origin of the one that makes it, and its place:
/// it does not share the process of the page it replaces.
#[test]
fn desktop_a_blank_document_with_an_opaque_origin_shares_no_process_of_another_site() {
    let script = "open $A/opaque-opener
wait-load 20
expect-eval self.origin null
expect-process-key http://127.0.0.1
press
eval window.popup=window.open('$B/ref-blank','w');typeof popup
wait-load 20
expect-tabs 2
tab 1
wait-load 20
expect-url $B/ref-blank
expect-process-key http://localhost
tab 0
eval popup.location='about:blank';true
wait 1
tab 1
wait-load 20
expect-eval document.URL about:blank
expect-eval self.origin null
expect-process-key opaque:
tab 0
press
eval typeof window.open('about:blank')
wait-load 20
expect-tabs 3
tab 1
wait-load 20
expect-eval document.URL about:blank
expect-process-key http://127.0.0.1";
    loopback_session(script, 12, |_| {});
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

/// `path:status:sized` of a document's image entries.
const TIMING_REPORT: &str = r#"<script>function report() { return performance.getEntriesByType('resource')
    .filter(e => e.initiatorType === 'img' && !e.name.endsWith('.ico')).map(e => [new URL(e.name).pathname, e.responseStatus, e.transferSize > 0].join(':')).sort().join('|'); }</script>"#;

/// In one process or in site processes, a document's entries hold its own
/// requests only. The network broker reports no headers of the redirects it
/// follows, so in site processes a redirect through another origin keeps
/// its sizes hidden.
fn check_resource_timing(multiprocess: &str, redirected_sized: bool) {
    loopback(|port| {
        let report = inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let script = dir.join("script");
            let steps = format!("open $A/timing-owner\nwait-load 20\nwait-eval !!window.child true\n\
                expect-eval report() /timing-hop:0:{redirected_sized}|/timing-own.svg:200:true\n\
                expect-eval window.child /timing-peer.svg:200:true\n");
            fs::write(&script, sites(&steps, port)).unwrap();
            cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
        report
    });
}

#[test]
fn desktop_resource_timing_stays_with_its_document() {
    check_resource_timing("1", false);
    check_resource_timing("0", true);
}

fn check_frame_channels(multiprocess: &str) {
    loopback(|port| {
        let report = inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let frame = if multiprocess == "1" { "expect-frames 1 20\n" } else { "" };
            let script = dir.join("script");
            let steps = format!("open $A/channel-owner\nwait-load 20\n{frame}wait-eval window.statusText ok\nexpect-eval window.namedContext replybox/true\n");
            fs::write(&script, sites(&steps, port)).unwrap();
            cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
        report
    });
}

/// The renderer asks the browser process for its images: a CORS request
/// granted or refused there keeps its answer on the way back.
#[test]
fn desktop_cors_images_keep_their_answer_across_processes() {
    let script = r#"open $A/canvas-owner
wait-load 20
wait-eval window.answers read/error
wait 1
reload
wait-load 20
wait-eval window.answers read/read"#;
    let (report, _, requests) = loopback_session(script, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    // The refused one is a load error, asked for once by each document: the
    // reload asks again.
    assert_eq!(requests.iter().filter(|r| r.path == "/canvas-refused.svg").count(), 2);
}

#[test]
fn desktop_scripted_calls_into_a_frame_accept_platform_objects() {
    // Each mode, with the frame in a realm with its own heap.
    for multiprocess in ["0", "1"] {
        loopback(|port| inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let script = dir.join("script");
            let expected = ["object/object"; 5].join(",");
            let steps = format!("open $A/frame-calls\nwait-load 20\nwait-eval window.got {expected}\n");
            fs::write(&script, sites(&steps, port)).unwrap();
            cmd.env("RABBITHOLE_SHARED_REALMS", "0").arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {}));
    }
}

const FRAME_CALLS: &str = concat!(
    "<!doctype html><iframe srcdoc=\"<script>function take(v) { return typeof v; } function make(k) { return make.all[k](); }",
    " make.all = [() => new URL('https://example.test/'), () => new Response(), () => new FormData(), () => Promise.resolve(1), () => new WeakMap()];</script>\"></iframe>",
    "<script>onload = () => { const values = [new URL('https://example.test/'), new Response(), new FormData(), Promise.resolve(1), new WeakMap()];",
    " window.got = values.map((v, k) => { try { return frames[0].take(v) + '/' + typeof frames[0].make(k); } catch (e) { return e.name; } }).join(); };</script>");

// Both documents replace what the page can replace (the script crate's realm
// guard tests use the same file), then exchange a message and a port. The data
// keeps to the types a cross-process message carries.
const TAMPER_OWNER: &str = r#"<!doctype html><script src="/realm-tamper.js"></script><script>
  const channel = new MessageChannel(), replies = {};
  const report = (name, data) => {
    replies[name] = data[0] + '|' + data[1] + '|' + seen.join();
    if (replies.window && replies.port) window.got = replies.window + ';' + replies.port;
  };
  addEventListener('message', (e) => {
    if (e.data !== 'ready') { report('window', e.data); return; }
    const data = { secret: 'MARKER', list: [1, -0, NaN, , 'MARKER'], map: new Map([['MARKER', 1]]), set: new Set(['MARKER']),
      date: new Date(0), big: 5n };
    data.self = data;
    tamper();
    channel.port1.onmessage = (m) => report('port', m.data);
    document.querySelector('iframe').contentWindow.postMessage(data, '*', [channel.port2]);
    channel.port1.postMessage(data);
  });
</script><iframe src="$B/tamper-child"></iframe>"#;
const TAMPER_CHILD: &str = r#"<!doctype html><script src="/realm-tamper.js"></script><script>
  const told = (x) => {
    let map = '', set = '';
    x.map.forEach((v, k) => { map += k + '=' + v; });
    x.set.forEach((v) => { set += v; });
    return [x.secret, x.list.length, 1 / x.list[1], x.list[2], 3 in x.list, map, set, x.date.getTime(), typeof x.big, x.self === x].join();
  };
  addEventListener('message', (e) => {
    const port = e.ports[0];
    port.onmessage = (m) => port.postMessage([told(m.data), seen.join()]);
    e.source.postMessage([told(e.data), seen.join()], '*');
  });
  tamper();
  parent.postMessage('ready', '*');
</script>"#;
const TAMPER_SCRIPT: &str = include_str!("../../crates/script/src/testdata/realm_tamper.js");

#[test]
fn desktop_tampered_realms_exchange_messages_without_seeing_records() {
    const COPY: &str = "MARKER,5,-Infinity,NaN,false,MARKER=1,MARKER,0,bigint,true";
    for multiprocess in ["0", "1"] {
        loopback(|port| inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let script = dir.join("script");
            let frame = if multiprocess == "1" { "expect-frames 1 20\n" } else { "" };
            let steps = format!("open $A/tamper-owner\nwait-load 20\n{frame}wait-eval window.got {COPY}||;{COPY}||\n");
            fs::write(&script, sites(&steps, port)).unwrap();
            cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {}));
    }
}

// Data-only values sent between documents of different sites, in both
// directions, directly and over a transferred port.
const CLONE_TYPES: &str = r#"
const sample = () => {
  const buffer = new Uint8Array([1, 2, 3, 4]).buffer;
  const data = { buffer, view: new Uint8Array(buffer, 1, 2), floats: new Float64Array([1.5]), data: new DataView(buffer, 3, 1),
    error: new RangeError('range', { cause: 'why' }), dom: new DOMException('dom', 'AbortError'), date: new Date(5), pattern: /a+/gi,
    map: new Map([[1n, new Set([2])]]), wrapped: [new Number(7), new String('s'), new Boolean(false)], holes: [1, , -0] };
  data.self = data;
  return data;
};
const told = (x) => [new Uint8Array(x.buffer).join('.'), x.view.constructor.name, x.view.join('.'), x.view.buffer === x.buffer,
  x.floats[0], x.data.getUint8(0), x.error.name, x.error.message, x.error.cause, x.dom.name, x.date.getTime(), String(x.pattern),
  x.map.get(1n).has(2), x.wrapped.map((w) => typeof w + w).join('.'), 1 in x.holes, 1 / x.holes[2], x.self === x].join();
"#;
const TYPES_OWNER: &str = r#"<!doctype html><script src="/clone-types.js"></script><script>
  const channel = new MessageChannel(), got = {};
  const note = (name, value) => {
    got[name] = value;
    const names = ['sent', 'received', 'port', 'unreadable', 'unreadablePort'];
    if (names.every((n) => n in got)) window.got = names.map((n) => got[n]).join(';');
  };
  addEventListener('messageerror', () => note('unreadable', 'messageerror'));
  addEventListener('message', (e) => {
    if (e.data === 'ready') {
      const frame = document.querySelector('iframe').contentWindow;
      channel.port1.onmessage = (m) => note('port', told(m.data));
      channel.port1.onmessageerror = () => note('unreadablePort', 'messageerror');
      frame.postMessage(sample(), '*', [channel.port2]);
    } else if (e.data.told) note('sent', e.data.told);
    else note('received', told(e.data));
  });
</script><iframe src="$B/types-child"></iframe>"#;
const TYPES_CHILD: &str = r#"<!doctype html><script src="/clone-types.js"></script><script>
  addEventListener('message', (e) => {
    const port = e.ports[0];
    e.source.postMessage({ told: told(e.data) }, '*');
    e.source.postMessage(sample(), '*');
    port.postMessage(sample());
    // A platform object the other site may not receive.
    e.source.postMessage(new Blob(['x']), '*');
    port.postMessage(new Blob(['x']));
  });
  parent.postMessage('ready', '*');
</script>"#;

#[test]
fn desktop_cross_site_messages_carry_data_types_and_report_the_rest() {
    const TOLD: &str = "1.2.3.4,Uint8Array,2.3,true,1.5,4,RangeError,range,why,AbortError,5,/a+/gi,true,object7.objects.objectfalse,false,-Infinity,true";
    loopback(|port| inspect_browser_with("1", 12, |cmd, dir| {
        let script = dir.join("script");
        let steps = format!("open $A/types-owner\nwait-load 20\nexpect-frames 1 20\nwait-eval window.got {TOLD};{TOLD};{TOLD};messageerror;messageerror\n");
        fs::write(&script, sites(&steps, port)).unwrap();
        cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
    }, |_| {}));
}

// A Module stays in its agent cluster. The top is told of one from another
// site's frame, and of one from a frame of its own site under that frame, which
// has a process of its own.
const MODULE_OWNER: &str = r#"<!doctype html><script>
  const got = [];
  addEventListener('messageerror', (e) => got.push(`${e.origin} error ${e.data}`));
  addEventListener('message', (e) => {
    got.push(`${e.origin} message ${e.data}`);
    if (got.length === 4) window.got = got.sort().join();
  });
</script><iframe src="$B/module-middle"></iframe>"#;
const MODULE_MIDDLE: &str = r#"<!doctype html><script>
  parent.postMessage(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0])), '*');
  parent.postMessage('after', '*');
</script><iframe src="$A/module-leaf"></iframe>"#;
const MODULE_LEAF: &str = r#"<!doctype html><script>
  top.postMessage(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0])), '$A');
  top.postMessage('after', '$A');
</script>"#;

#[test]
fn desktop_modules_from_other_processes_are_messageerrors() {
    let script = r#"open $A/module-owner
wait-load 20
expect-frames 2 20
wait-eval window.got==='$A error null,$A message after,$B error null,$B message after' true
tabs"#;
    let (report, _, _) = loopback_session(script, 12, |_| {});
    let owner = report.lines().find(|line| line.starts_with("  tab ")).expect("owner process");
    let frames = report.lines().filter(|line| line.starts_with("  isolated-frame ")).collect::<Vec<_>>();
    assert_eq!(frames.len(), 2, "{report}");
    let leaf = frames.iter().find(|line| line.contains(" site=http://127.0.0.1 ")).expect("same-site frame");
    assert_ne!(sandboxed_pid(owner, &report), sandboxed_pid(leaf, &report), "{report}");
}

#[test]
fn desktop_consent_frame_is_revealed_above_the_owner_mask() {
    let script = r#"open $A/consent-owner
wait-load 20
expect-frames 1 20
wait-eval window.consentState shown
wait 1
shot consent"#;
    let (report, _, requests) = loopback_session(script, 12, |dir| {
        let shot = image::open(dir.join("consent.png")).unwrap().into_rgb8();
        // The owner's background, dimmed by the mask (0.8 of #2468ac).
        let dimmed = |c: u8| (f32::from(c) * 0.8).round() as i32;
        let near = |p: [u8; 3], q: [i32; 3]| p.iter().zip(q).all(|(&a, b)| (i32::from(a) - b).abs() <= 3);
        let owner = [dimmed(0x24), dimmed(0x68), dimmed(0xac)];
        let top = (0..shot.height()).find(|&y| near(shot.get_pixel(600, y).0, owner)).expect("owner viewport");
        assert!(near(shot.get_pixel(20, top + 20).0, owner), "mask over the owner");
        // The dialog at the centre of the frame, undimmed, and the frame's
        // own translucent backdrop over its white page.
        assert_eq!(shot.get_pixel(190, top + 140).0, [0x33, 0xaa, 0x33], "dialog above the mask");
        assert_eq!(shot.get_pixel(60, top + 60).0, [0xff, 0xff, 0xff], "frame page above the mask");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    assert_eq!(requests.iter().filter(|r| r.path == "/consent-ui").count(), 1, "{requests:?}");
}

/// The viewport's top row in a shot (the owner background at x = 600, clear of the box).
fn matte_top(shot: &image::RgbImage) -> u32 {
    (0..shot.height()).find(|&y| shot.get_pixel(600, y).0 == [0x24, 0x68, 0xac]).expect("owner viewport")
}

fn near(p: [u8; 3], q: [i32; 3]) -> bool {
    p.iter().zip(q).all(|(&a, b)| (i32::from(a) - b).abs() <= 3)
}

/// Run one owner page with a cross-origin child and look at the shot.
fn check_matte(path: &str, check: impl FnOnce(&image::RgbImage, u32)) {
    let script = format!("open $A{path}\nwait-load 20\nexpect-frames 1 20\nwait 1\nshot matte");
    let (report, _, requests) = loopback_session(&script, 12, |dir| {
        let shot = image::open(dir.join("matte.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        check(&shot, top);
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    assert_eq!(requests.iter().filter(|r| r.path == "/matte-child" || r.path == "/warp-child").count(), 1, "{requests:?}");
}

#[test]
fn desktop_frame_under_a_translucent_owner_overlay_shows_through_it() {
    check_matte("/matte-dim", |shot, top| {
        // The frame's white page under a 0.2 black overlay: 204 gray.
        for (x, y) in [(50, 50), (190, 140), (330, 230)] {
            let p = shot.get_pixel(x, top + y).0;
            assert!(near(p, [204; 3]), "({x}, {y}) is {p:?}");
        }
        assert!(near(shot.get_pixel(20, top + 20).0, [0x24, 0x68, 0xac]), "owner outside the box");
    });
}

#[test]
fn desktop_frame_of_another_process_is_sharp_on_a_zoomed_page() {
    let script = "open $A/zoom-lines\nwait-load 20\nexpect-frames 1 20\nwait 1\nshot flat\npinch 190 140 3\nwait 2\nshot zoomed\npinch 190 140 0.1\nwait 1\nshot again";
    let (report, _, _) = loopback_session(script, 30, |dir| {
        let shot = |name: &str| image::open(dir.join(name)).unwrap().into_rgb8();
        let (flat, zoomed, again) = (shot("flat.png"), shot("zoomed.png"), shot("again.png"));
        let top = matte_top(&flat);
        let row: Vec<[u8; 3]> = (60..500).map(|x| zoomed.get_pixel(x, top + 140).0).collect();
        // Every CSS px is three px wide, with nothing between the colours.
        assert!(row.iter().all(|&p| near(p, [255, 0, 0]) || near(p, [0, 255, 0])), "{:?}", &row[..12]);
        let edges = row.windows(2).filter(|w| w[0] != w[1]).count();
        assert!((144..=149).contains(&edges), "{edges} edges in 440 px");
        assert!(flat == again, "unzoomed, the page is as it was");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

fn reddish(p: [u8; 3]) -> bool { near(p, [0xcc, 0x22, 0x22]) }
fn bluish(p: [u8; 3]) -> bool { near(p, [0x22, 0x22, 0xcc]) }

#[test]
fn desktop_rotated_frame_shows_the_child_turned_and_keeps_the_owner_around_it() {
    // rotate(90deg) about the box centre (190, 140): the child's left half ends up on top.
    check_matte("/warp-rotate", |shot, top| {
        // child (75, 50) -> (240, 65); child (225, 150) -> (140, 215).
        let (a, b) = (shot.get_pixel(240, top + 65).0, shot.get_pixel(140, top + 215).0);
        assert!(reddish(a), "turned left half is {a:?}");
        assert!(bluish(b), "turned right half is {b:?}");
        // The turned box is 200 wide: x 90..290. Beside it the owner shows.
        let (side, far) = (shot.get_pixel(70, top + 140).0, shot.get_pixel(310, top + 140).0);
        assert!(near(side, [0x24, 0x68, 0xac]) && near(far, [0x24, 0x68, 0xac]), "owner beside the box: {side:?} {far:?}");
    });
}

#[test]
fn desktop_scaled_frame_is_drawn_larger_and_a_click_reaches_the_child_point_under_it() {
    check_matte("/warp-scale", |shot, top| {
        // scale(1.5) from the corner (40, 40): the box covers 40..490 by 40..340.
        let (a, b) = (shot.get_pixel(100, top + 100).0, shot.get_pixel(400, top + 300).0);
        assert!(reddish(a), "{a:?}");
        assert!(bluish(b), "{b:?}");
        assert!(near(shot.get_pixel(500, top + 100).0, [0x24, 0x68, 0xac]), "owner beside the scaled box");
    });
    // Child (75, 50) is at (40 + 1.5 * 75, 40 + 1.5 * 50) = (152.5, 115); it reports 5 px steps: (15, 10).
    let script = "open $A/warp-scale\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 152 115\nwait-eval window.lastAt 15,10";
    let (report, _, _) = loopback_session(script, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    // And a rotated one: child (75, 50) is at (240, 65).
    let script = "open $A/warp-rotate\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 240 65\nwait-eval window.lastAt 15,10";
    let (report, _, _) = loopback_session(script, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

#[test]
fn desktop_frame_inside_an_opacity_group_is_blended_with_the_owner() {
    check_matte("/matte-opacity", |shot, top| {
        // Half white over the owner's #2468ac.
        let want = [(0x24 + 255) / 2, (0x68 + 255) / 2, (0xac + 255) / 2];
        let p = shot.get_pixel(190, top + 140).0;
        assert!(near(p, want), "{p:?}, want {want:?}");
    });
}

#[test]
fn desktop_frame_in_a_rounded_overflow_clip_shows_the_owner_in_the_corner() {
    check_matte("/matte-round", |shot, top| {
        assert!(near(shot.get_pixel(41, top + 41).0, [0x24, 0x68, 0xac]), "the corner is clipped away");
        assert!(near(shot.get_pixel(190, top + 140).0, [255; 3]), "the centre shows the frame");
    });
}

#[test]
fn desktop_frame_partly_covered_by_an_overlay_shows_both_parts() {
    check_matte("/matte-part", |shot, top| {
        assert!(near(shot.get_pixel(100, top + 140).0, [204; 3]), "under the overlay");
        assert!(near(shot.get_pixel(300, top + 140).0, [255; 3]), "beside the overlay");
    });
}

#[test]
fn desktop_nested_frames_compose_under_an_owner_overlay() {
    let script = "open $A/matte-nested\nwait-load 20\nexpect-frames 2 20\nwait 1\nshot matte";
    let (report, _, requests) = loopback_session(script, 12, |dir| {
        let shot = image::open(dir.join("matte.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        // The middle frame's white page, then its own child, both under the dimmer.
        assert!(near(shot.get_pixel(300, top + 200).0, [204; 3]), "middle");
        let leaf = shot.get_pixel(110, top + 110).0;
        assert!(near(leaf, [(0x33 * 204 + 127) / 255, (0xbb * 204 + 127) / 255, (0x33 * 204 + 127) / 255]), "grandchild is {leaf:?}");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    assert_eq!(requests.iter().filter(|r| r.path == "/matte-leaf").count(), 1, "{requests:?}");
}

#[test]
fn desktop_cross_origin_frame_inside_a_local_frame_composes_under_an_owner_overlay() {
    let script = "open $A/matte-local\nwait-load 20\nexpect-frames 1 20\nwait 1\nshot matte";
    let (report, _, requests) = loopback_session(script, 12, |dir| {
        let shot = image::open(dir.join("matte.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        // The local document's yellow page, and the cross-origin frame's white page at (60, 60), both dimmed.
        let page = shot.get_pixel(300, top + 200).0;
        assert!(near(page, [204, 163, 0]), "local page is {page:?}");
        for (x, y) in [(70, 70), (160, 110), (250, 150)] {
            let p = shot.get_pixel(x, top + y).0;
            assert!(near(p, [204; 3]), "({x}, {y}) is {p:?}");
        }
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    assert_eq!(requests.iter().filter(|r| r.path == "/matte-child").count(), 1, "{requests:?}");
}

#[test]
fn desktop_clicks_reach_a_cross_origin_frame_in_a_local_frame_unless_the_owner_layer_takes_them() {
    let pass = "open $A/matte-local-pass\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 160 110\nwait-eval window.childClicks 1\nexpect-eval window.ownerClicks 0";
    let (report, _, _) = loopback_session(pass, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    let block = "open $A/matte-local-block\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 160 110\nwait-eval window.ownerClicks 1\nwait 1\nexpect-eval window.childClicks 0";
    let (report, _, _) = loopback_session(block, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

#[test]
fn desktop_clicks_pass_a_non_interactive_overlay_and_stop_at_an_interactive_one() {
    // A dimmer that ignores the pointer: the click reaches the frame, not the owner.
    let pass = "open $A/matte-pass\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 190 140\nwait-eval window.childClicks 1\nexpect-eval window.ownerClicks 0";
    let (report, _, _) = loopback_session(pass, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    // A dimmer that takes the pointer: the click goes to the owner only.
    let block = "open $A/matte-block\nwait-load 20\nexpect-frames 1 20\nwait 1\nclick 190 140\nwait-eval window.ownerClicks 1\nwait 1\nexpect-eval window.childClicks 0";
    let (report, _, _) = loopback_session(block, 12, |_| {});
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

#[test]
fn desktop_remote_frame_channels_relay_queued_messages_and_nested_ports() {
    check_frame_channels("1");
}

#[test]
fn desktop_local_frame_channels_relay_queued_messages_and_nested_ports() {
    check_frame_channels("0");
}

fn check_named_frame_peers(multiprocess: &str) {
    loopback(|port| {
        let report = inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let frame = if multiprocess == "1" { "expect-frames 2 20\n" } else { "" };
            let script = dir.join("script");
            let steps = format!("open $A/peer-owner\nwait-load 20\n{frame}wait-eval window.peerStatus!=='pending' true\nexpect-eval window.peerStatus ok\n");
            fs::write(&script, sites(&steps, port)).unwrap();
            cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
        report
    });
}

#[test]
fn desktop_remote_named_frame_peers_exchange_messages_and_a_port() {
    check_named_frame_peers("1");
}

#[test]
fn desktop_local_named_frame_peers_exchange_messages_and_a_port() {
    check_named_frame_peers("0");
}

// Links with their own referrer policy, and `location`, navigating frames
// of another site after `pushState`; the last two frames follow a link of
// their own.
const REFERRER_OWNER: &str = r#"<!doctype html>
<iframe name=f1 src="$B/ref-blank"></iframe><iframe name=f2 src="$B/ref-blank"></iframe>
<iframe name=f3 src="$B/ref-blank"></iframe><iframe name=f4 src="$B/ref-blank"></iframe>
<iframe name=f5 src="$B/ref-blank"></iframe><iframe name=f6 src="$B/ref-blank"></iframe>
<iframe id=s7></iframe><iframe id=s8></iframe>
<iframe name=f9 src="$B/ref-blank"></iframe><iframe name=f10 src="$B/ref-blank"></iframe>
<a id=a9 target=f9 href="$B/ref-hit-9" referrerpolicy=same-origin>9</a>
<a id=a10 target=f10 href="$B/ref-hit-10" referrerpolicy=strict-origin-when-cross-origin>10</a>
<a id=a1 target=f1 href="$B/ref-hit-1">1</a>
<a id=a2 target=f2 href="$B/ref-hit-2" referrerpolicy=unsafe-url>2</a>
<a id=a3 target=f3 href="$B/ref-hit-3" referrerpolicy=no-referrer>3</a>
<a id=a4 target=f4 href="/ref-hit-4" referrerpolicy=origin>4</a>
<a id=a5 target=f5 href="/ref-hit-5">5</a>
<script>
const hits = new Set();
addEventListener('message', e => { hits.add(e.data); window.hits = hits.size; });
onload = () => {
    history.pushState(null, '', '/ref-pushed?t=1');
    for (const a of [a1, a2, a3, a4, a5, a9, a10]) a.click();
    frames['f6'].location = location.origin + '/ref-hit-6';
    s7.src = '$B/ref-self?7';
    s8.src = '$B/ref-self?8';
};
</script>"#;

fn check_frame_referrers(multiprocess: &str) {
    let (report, port, requests) = loopback(|port| inspect_browser_with(multiprocess, 12, |cmd, dir| {
        let script = dir.join("script");
        fs::write(&script, sites("open $A/ref-owner\nwait-load 20\nwait-eval window.hits===10 true\n", port)).unwrap();
        cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
    }, |_| {}));
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    let (a, b) = (format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}"));
    let current = format!("{a}/ref-pushed?t=1");
    // For a frame of another process the browser fills in the origin only:
    // less than `unsafe-url` allows.
    let isolated = multiprocess == "1";
    let unsafe_url = |full: String, origin: &str| if isolated { format!("{origin}/") } else { full };
    let expected = [
        Some(format!("{a}/")), Some(unsafe_url(current.clone(), &a)), None, Some(format!("{a}/")), Some(current.clone()), Some(current.clone()),
        Some(unsafe_url(format!("{b}/ref-self-pushed?7"), &b)), None,
        // To another site: nothing for `same-origin`, the origin for the
        // default policy written out.
        None, Some(format!("{a}/")),
    ];
    let sent: Vec<_> = (1..=10).map(|n| {
        let path = format!("/ref-hit-{n}");
        requests.iter().find(|r| r.path == path).and_then(|r| r.referer.clone())
    }).collect();
    assert_eq!(sent, expected, "{report}");
}

// The top page's own link, `location` and form after `pushState`.
fn check_top_page_referrers(multiprocess: &str) {
    const KINDS: [(&str, &str); 5] = [
        ("link", "click 20 15"),
        ("link-noref", "click 20 15"),
        ("location", "eval location = '/ref-top-hit-location'; true"),
        ("form", "click 20 45"),
        ("form-noref", "click 20 45"),
    ];
    let (report, port, requests) = loopback(|port| inspect_browser_with(multiprocess, 12, |cmd, dir| {
        let script = dir.join("script");
        let steps: String = KINDS.iter().map(|(kind, act)| format!("open $A/ref-top?{kind}\nwait-load 20\nwait 1\n{act}\nwait 2\nexpect-url /ref-top-hit-{kind}\n")).collect();
        fs::write(&script, sites(&steps, port)).unwrap();
        cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
    }, |_| {}));
    for (kind, _) in KINDS {
        let sent = requests.iter().find(|r| r.path == format!("/ref-top-hit-{kind}")).map(|r| r.referer.clone());
        let expected = (!kind.ends_with("noref")).then(|| format!("http://127.0.0.1:{port}/ref-top-pushed?{kind}"));
        assert_eq!(sent, Some(expected), "{kind}\n{report}");
    }
}

#[test]
fn desktop_isolated_page_navigations_keep_the_referrer_of_the_pushed_address() {
    check_top_page_referrers("1");
}

#[test]
fn desktop_local_page_navigations_keep_the_referrer_of_the_pushed_address() {
    check_top_page_referrers("0");
}

// A tab a frame's link opens after the frame's `pushState`, with and without
// `rel=noreferrer`.
fn check_frame_tab_referrers(multiprocess: &str) {
    let (report, port, requests) = loopback(|port| inspect_browser_with(multiprocess, 12, |cmd, dir| {
        let script = dir.join("script");
        let steps = "open $A/ref-tab-owner\nwait-load 20\nwait 2\nclick 20 15\nwait 2\nexpect-tabs 2\ntab 0\nwait 1\nclick 20 45\nwait 2\nexpect-tabs 3\n";
        fs::write(&script, sites(steps, port)).unwrap();
        cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
    }, |_| {}));
    let sent: Vec<_> = ["/ref-tab-1", "/ref-tab-2"].iter()
        .map(|path| requests.iter().find(|r| r.path == *path).map(|r| r.referer.clone())).collect();
    assert_eq!(sent, [Some(Some(format!("http://localhost:{port}/ref-tabframe-pushed"))), Some(None)], "{report}");
}

#[test]
fn desktop_remote_frame_tab_keeps_the_referrer_of_the_pushed_address() {
    check_frame_tab_referrers("1");
}

#[test]
fn desktop_local_frame_tab_keeps_the_referrer_of_the_pushed_address() {
    check_frame_tab_referrers("0");
}

#[test]
fn desktop_remote_frame_navigations_keep_the_referrer_policy() {
    check_frame_referrers("1");
}

#[test]
fn desktop_local_frame_navigations_keep_the_referrer_policy() {
    check_frame_referrers("0");
}

fn check_ancestor_messages(multiprocess: &str) {
    let isolated = multiprocess == "1";
    loopback(|port| {
        let report = inspect_browser_with(multiprocess, 12, |cmd, dir| {
            let script = dir.join("script");
            fs::write(&script, sites(&anc_script(isolated), port)).unwrap();
            cmd.arg("ui-session").arg(script).arg("--shots").arg(dir);
        }, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
        report
    });
}

#[test]
fn desktop_remote_descendants_message_every_ancestor_and_get_replies() {
    check_ancestor_messages("1");
}

#[test]
fn desktop_single_process_descendants_message_every_ancestor_and_get_replies() {
    check_ancestor_messages("0");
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
wait-shown 220 25 2468ac 220 85 cc8811 220 145 33bbee
shot nested
click 60 265
type root
expect-eval document.getElementById('owner').value root
wait-shown 220 85 cc8811 220 145 33bbee
click 60 85
type mid
wait-eval window.reported middle:mid
wait-shown 220 85 cc8811 220 145 33bbee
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
wait-shown 220 85 2468ac 220 145 2468ac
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
wait-shown 80 130 a165bb 190 130 cc8811 400 90 33bbee
click 80 130
wait-eval window.actions C
wait-shown 190 130 cc8811
click 190 130
wait-eval window.actions CF
wait-shown 400 90 33bbee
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
wait-shown 400 90 33bbee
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
fn desktop_visible_passive_frames_do_not_deliver_clicks_through_to_the_owner() {
    // At scroll zero, swapping fixed and absolute changes only the anchor.
    // A computed style can arrive before the next browser paint. Present
    // each new owner snapshot before targeting it, including the wheel on
    // the background. A stale ownership map intentionally blocks input.
    // Each change also colours a mark in the foreground: once one picture has
    // that colour and the frame as it must be, a press goes by that state.
    // Count all owner clicks to detect a click leaking through the child.
    let script = r#"open $A/layer-owner
wait-load 20
expect-frames 2
eval document.addEventListener('click', e => { if (e.target.id !== 'cover') window.actions += 'B'; }); true
eval document.getElementById('cover').innerHTML = '<i id=mark style="position:absolute;left:0;top:0;width:10px;height:10px"></i>'; window.mark = c => { document.getElementById('mark').style.background = '#' + c; }; mark('ff0000'); true
wait-shown 45 85 ff0000 190 130 cc8811
shot initial
click 190 130
wait-eval window.actions F
eval document.getElementById('fixed').style.position = 'absolute'; mark('00ff00')
wait-eval getComputedStyle(document.getElementById('fixed')).position absolute
expect-eval window.scrollY 0
wait-shown 45 85 00ff00 190 130 cc8811
shot stationary
wheel 990 440 0 54
shot moving
wait-eval window.scrollY 54
wait-shown 190 60 cc8811 190 155 2468ac
click 190 60
wait-eval window.actions FF
wait-shown 190 60 cc8811 190 155 2468ac
click 190 155
wait-eval window.actions FFB
eval document.getElementById('fixed').style.position = 'fixed'; mark('0000ff')
wait-eval getComputedStyle(document.getElementById('fixed')).position fixed
expect-eval window.scrollY 54
wait-shown 45 85 0000ff 190 155 cc8811
eval document.getElementById('fixed').style.pointerEvents = 'none'; mark('ffff00')
wait-eval getComputedStyle(document.getElementById('fixed')).pointerEvents none
expect-eval window.scrollY 54
wait-shown 45 85 ffff00 190 155 cc8811
shot passive
click 190 155
expect-eval window.actions FFB
wait-shown 45 85 ffff00 80 130 a165bb
click 80 130
wait-eval window.actions FFBC
eval document.getElementById('fixed').style.pointerEvents = 'auto'; mark('00ffff')
wait-eval getComputedStyle(document.getElementById('fixed')).pointerEvents auto
expect-eval window.scrollY 54
wait-shown 45 85 00ffff 190 155 cc8811
shot active
click 190 155
wait-eval window.actions FFBCF
eval document.getElementById('fixed').style.visibility = 'hidden'; mark('ff00ff')
wait-eval getComputedStyle(document.getElementById('fixed')).visibility hidden
expect-eval window.scrollY 54
wait-shown 45 85 ff00ff 190 155 2468ac
shot hidden
click 190 155
wait-eval window.actions FFBCFB
eval document.getElementById('fixed').style.visibility = 'visible'; mark('00ff00')
wait-eval getComputedStyle(document.getElementById('fixed')).visibility visible
expect-eval window.scrollY 54
wait-shown 45 85 00ff00 190 155 cc8811
shot restored
click 190 155
wait-eval window.actions FFBCFBF
expect-frames 2"#;
    let (_, _, requests) = loopback_session(script, 12, |dir| {
        let owner = [0x24, 0x68, 0xac];
        let child = [0xcc, 0x88, 0x11];
        for (name, upper, lower) in [
            ("initial", owner, child), ("stationary", owner, child),
            ("moving", child, owner), ("passive", owner, child), ("active", owner, child),
            ("hidden", owner, owner), ("restored", owner, child),
        ] {
            let shot = image::open(dir.join(format!("{name}.png"))).unwrap().into_rgb8();
            let top = (0..shot.height()).find(|&y| shot.get_pixel(990, y).0 == owner).unwrap();
            assert_eq!(shot.get_pixel(190, top + 60).0, upper, "{name} upper");
            assert_eq!(shot.get_pixel(190, top + 155).0, lower, "{name} lower");
            assert_eq!(shot.get_pixel(80, top + 130).0, [0xa1, 0x65, 0xbb], "{name} foreground");
        }
    });
    assert_eq!(requests.iter().filter(|r| r.path == "/layer-fixed").count(), 1, "{requests:?}");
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
fn desktop_the_list_of_a_nested_select_ends_when_the_page_zooms() {
    let script = r#"phone
open $A/input-owner
wait-load 20
wait-eval window.reported ready
expect-frames 2
click 60 196
expect-list open
eval document.head.insertAdjacentHTML('beforeend', '<meta id=meta name=viewport content="width=device-width,initial-scale=2">')
wait-eval visualViewport.scale 2
expect-list closed
eval document.getElementById('meta').content = 'width=device-width,initial-scale=1'
wait-eval visualViewport.scale 1
click 60 196
expect-list open
key Escape
eval document.getElementById('meta').content = 'width=device-width,initial-scale=2'
wait-eval visualViewport.scale 2
click 60 196
expect-list open
wait-eval visualViewport.scale 1
key Escape
eval document.getElementById('meta').content = 'width=device-width,minimum-scale=2'
wait-eval visualViewport.scale 2
click 60 196
expect-list closed
expect-eval window.reported ready"#;
    let (report, _, _) = loopback_session(script, 12, |_| {});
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
            // The page plays without a tap: video starts by itself only where allowed.
            command.env("RH_AUTOPLAY", "1");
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

#[test]
fn desktop_scales_a_full_viewport_remote_frame_without_changing_its_css_geometry() {
    // The device viewport exceeds the three-megapixel child surface limit.
    let (report, _, seen) = loopback(|port| {
        inspect_browser(12, |cmd, dir| {
            cmd.env("RH_BENCH_SCALE", "2").env("RH_BENCH_SCROLL", "0,0")
                .arg("ui-bench").arg(sites("$A/dense-owner", port))
                .args(["--seconds", "25", "--size", "2400x1520",
                    "--until", "typeof window.answer === 'string'",
                    "--eval", "window.answer", "--shot"]).arg(dir.join("dense.png"));
        }, |dir| {
            let shot = image::open(dir.join("dense.png")).unwrap().to_rgb8();
            assert_eq!(shot.dimensions(), (2400, 1400));
            assert_eq!(shot.get_pixel(50, 50).0, [0xa7, 0x34, 0x70]);
            assert_eq!(shot.get_pixel(1000, 600).0, [0x16, 0xc7, 0x84]);
            assert_eq!(shot.get_pixel(2150, 1350).0, [0x16, 0xc7, 0x84]);
            assert_eq!(shot.get_pixel(2300, 1350).0, [0x17, 0x54, 0xb2]);
        })
    });
    for line in ["mode: renderer process", "until: reached", "eval: '1200,700,2'", "isolated frames painted: 1/1"] {
        assert!(report.contains(line), "{report}");
    }
    assert_eq!(seen.iter().filter(|r| r.path == "/dense-peer").count(), 1);
}

/// A frame of another site much larger than the window is shown, with fewer
/// pixels, from the start or once it grows; it was a grey box.
#[test]
fn desktop_a_remote_frame_taller_than_a_surface_is_shown_and_takes_clicks() {
    let script = ["grows", "tall"].map(|page| format!("open $A/{page}-owner
wait-load 20
wait-eval window.seen.inner 14000
eval window.loads=seen.loads;true
expect-frames 1
wait-shown 150 100 16c784
shot {page}
click 120 90
wait-eval window.seen.click 120,90
expect-eval window.seen.loads===window.loads true")).join("\n");
    loopback_session(&script, 12, |dir| {
        for page in ["grows", "tall"] {
            let shot = image::open(dir.join(format!("{page}.png"))).unwrap().into_rgb8();
            let top = matte_top(&shot);
            assert!(near(shot.get_pixel(150, top + 100).0, [0x16, 0xc7, 0x84]), "{page}: {:?}", shot.get_pixel(150, top + 100));
        }
    });
}

/// Who receives the pointer, per case and point: the browser must route a move, a press and a wheel
/// to the cross-origin child or to the owner exactly where Chrome does (the expectations in
/// `support/frame_input.rs`). `names` picks the cases, a few pages per browser session.
fn check_input_routing(names: &[&str]) {
    // A session lives 150 s at most.
    for chunk in names.chunks(5) {
        let mut script = String::new();
        for name in chunk {
            let (_, _, _, points) = frame_input::CASES.iter().find(|c| c.0 == *name).unwrap_or_else(|| panic!("no case {name}"));
            // A hidden frame is never painted: wait for its page instead.
            let ready = if ["iframe-visibility-hidden", "clip-path-circle0", "clip-path-inset50", "opacity0-clip-circle"].contains(name) { "wait 3" } else { "expect-frames 1 20\nwait 1" };
            script += &format!("open $A/in-{name}\nwait-load 20\n{ready}\n");
            for &(_, x, y, expected) in *points {
                script += &format!("eval window.log = []\nclick {x} {y}\nwheel {x} {y} 0 10\nwait 1\n");
                script += &format!("wait-eval seen() {expected}\nwait 0.5\nexpect-eval seen() {expected}\n");
                // The wheel may have scrolled the owner.
                script += "eval scrollTo(0, 0)\nwait 0.3\n";
            }
        }
        let (report, _, _) = loopback_session(&script, 12, |_| {});
        assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
    }
}

#[test]
fn desktop_pointer_over_a_frame_under_owner_layers_goes_where_chrome_sends_it() {
    // A dimmer that ignores the pointer lets it through, whatever it paints (even all of the frame);
    // anything that takes the pointer above the frame, painted or not, keeps it.
    check_input_routing(&["plain", "dim-pe-none", "dim-translucent", "overlay-empty-div", "overlay-transparent-bg",
        "overlay-opaque", "overlay-opaque-pe-none", "overlay-partial", "overlay-partial-empty"]);
}

#[test]
fn desktop_pointer_follows_the_stacking_order_between_a_frame_and_owner_layers() {
    check_input_routing(&["overlay-below-z", "overlay-above-z", "overlay-sibling-before", "owner-pe-none-child-auto"]);
}

#[test]
fn desktop_pointer_reaches_hidden_frames_unless_they_ignore_it() {
    // Opacity and filters do not take part in hit testing; a frame that is not rendered passes the
    // pointer to what lies below. (A visible frame with pointer-events: none blocks it instead, on
    // purpose, unlike other browsers: see `desktop_visible_passive_frames_do_not_deliver_clicks_through_to_the_owner`.)
    check_input_routing(&["iframe-opacity0", "wrapper-opacity0", "iframe-opacity-half", "wrapper-opacity-half", "filter-opacity",
        "iframe-visibility-hidden", "opacity0-pe-none-below", "mask-all-transparent", "mask-gradient"]);
}

#[test]
fn desktop_pointer_outside_a_clipped_frame_goes_to_the_owner() {
    check_input_routing(&["clip-path-circle", "clip-path-inset", "rounded-overflow-wrapper", "iframe-border-radius",
        "overflow-clip-partial", "transform-translate", "clip-path-circle0", "clip-path-inset50", "opacity0-clip-circle"]);
}

/// The browser decides what a frame in another process may use: delegated or
/// not, turned off by the owner's header, after a navigation to another site,
/// and level by level.
#[test]
fn desktop_isolated_frames_get_only_the_delegated_permissions() {
    let script = r#"open $A/policy-owner
wait-load 20
wait-eval window.reports.length 7
expect-frames 6
expect-eval window.reports.sort().join() bare:,leaf:camera,mid:camera+fullscreen,move:camera+microphone,moved:,no:,yes:camera+autoplay+fullscreen
open $A/policy-disabled
wait-load 20
wait-eval window.reports.length 1
expect-frames 1
expect-eval window.reports.join() header:autoplay"#;
    loopback_session(script, 12, |_| {});
}

/// The second press and Escape arrive in one UI turn. The owner has work
/// to do as it leaves. Its player must hear that press exactly once, in
/// the 300 px box it has back on the page, with a fresh activation. It
/// enters again after its owner's `fullscreenchange` for the exit.
#[test]
fn desktop_isolated_frames_fullscreen_press_waits_for_a_busy_owner() {
    let script = r#"open $A/fs-busy-owner
wait-load 20
wait-eval window.seen['busy.ready'] true
expect-frames 1
shot before
click 60 75
wait-eval window.full()+window.seen['busy.full'] playertrue
wait-eval window.seen['busy.press'] 1/300
wait-eval Number(window.seen['busy.width'])===innerWidth true
shot covering
key-now Escape
click 60 75
wait-eval window.finishedExit true
wait-eval window.seen['busy.press'] 2/300
wait-eval window.full()+window.seen['busy.full'] playertrue
expect-eval window.misses 0
expect-eval window.seen['busy.press'] 2/300"#;
    loopback_session(script, 12, |_| {});
}

/// A player in another process goes fullscreen through the browser: only a
/// granted one, at every level, and the frame element does not outlive it.
#[test]
fn desktop_isolated_frames_fullscreen_only_when_delegated() {
    let script = r#"open $A/fs-owner
wait-load 20
wait-eval window.seen['granted.ready']+window.seen['denied.ready'] truetrue
expect-frames 2
shot before
click 60 225
wait-eval window.seen['denied.refused'] true
expect-eval window.full() none
click 60 75
wait-eval window.full() granted
wait-eval window.seen['granted.full'] true
wait-eval Number(window.seen['granted.width'])===innerWidth true
key Escape
wait-eval window.seen['granted.full'] false
wait-eval window.full() none
shot again
click 60 75
wait-eval window.full()+window.seen['granted.full'] grantedtrue
eval document.exitFullscreen();true
wait-eval window.full() none
wait-eval window.seen['granted.full'] false
shot third
click 60 75
wait-eval window.full()+window.seen['granted.full'] grantedtrue
eval document.getElementById('granted').contentWindow.postMessage('move','$B');true
wait-eval window.seen['next.ready'] true
wait-eval window.full() none
open $A/fs-nested
wait-load 20
wait-eval window.seen['leaf.ready'] true
expect-frames 2
shot nested
click 60 75
wait-eval window.full() mid
wait-eval window.seen['leaf.full'] true
wait-eval Number(window.seen['leaf.width'])===innerWidth true
eval document.exitFullscreen();true
wait-eval window.seen['leaf.full'] false"#;
    // On a starved machine a renderer can stand still past those limits, and
    // the request is then rightly refused or taken back. Only a session in
    // which that happened is repeated, twice at most; any other failure counts.
    for repeats_left in (0..3).rev() {
        STALLS.lock().unwrap().clear();
        let run = std::panic::catch_unwind(|| { loopback_session(script, 12, |_| {}); });
        let Err(failure) = run else { return };
        let stalls = STALLS.lock().unwrap().clone();
        if repeats_left == 0 || stalls.is_empty() { std::panic::resume_unwind(failure); }
        // Not eprintln!: the harness hides that when the test passes.
        writeln!(std::io::stderr(), "fullscreen test: a page stood still for {stalls:?} ms, repeating the session").unwrap();
    }
}

/// Page -> local -> local -> cross-origin: the leaf shows through the owner's
/// dimmer, and clicks and wheel steps reach it.
#[test]
fn desktop_frame_two_local_documents_down_is_composed_and_takes_input() {
    // The leaf is at (60, 60) in the page, 200 by 100.
    let script = "open $A/deep-owner\nwait-load 20\nexpect-frames 1 20\nwait 1\nshot deep\nclick 110 90\nwait-eval window.seen.join() leaf:10,6\nwheel 110 90 0 40\nwait-eval window.seen.includes('at-y:40') true";
    let (report, _, _) = loopback_session(script, 14, |dir| {
        let shot = image::open(dir.join("deep.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        for (x, y) in [(61, 61), (160, 110), (258, 158)] {
            let p = shot.get_pixel(x, top + y).0;
            assert!(near(p, [41, 150, 41]), "({x}, {y}) is {p:?}");
        }
        let beside = shot.get_pixel(55, top + 110).0;
        assert!(near(beside, [204, 163, 0]), "the local document around it is {beside:?}");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

/// Page -> cross-origin -> cross-origin, the middle frame not turned: the leaf
/// is composed in place.
#[test]
fn desktop_frame_inside_a_cross_origin_frame_is_composed_and_takes_a_click() {
    let script = "open $A/chain-straight\nwait-load 20\nexpect-frames 2 20\nwait 1\nshot chain\nclick 110 90\nwait-eval window.seen.join() leaf:10,6";
    let (report, _, _) = loopback_session(script, 14, |dir| {
        let shot = image::open(dir.join("chain.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        for (x, y) in [(61, 61), (160, 110), (258, 158)] {
            let p = shot.get_pixel(x, top + y).0;
            assert!(near(p, [0x33, 0xbb, 0x33]), "({x}, {y}) is {p:?}");
        }
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

/// The same with the middle frame turned: a frame inside it cannot be placed
/// (only its owner's own box is), so it must show nothing and take nothing.
/// It was drawn, and took clicks, as if its owner were not turned.
#[test]
fn desktop_frame_inside_a_turned_cross_origin_frame_is_never_misplaced() {
    // The leaf's centre lands at about (184, 119).
    let script = "open $A/chain-turned\nwait-load 20\nexpect-frames 2 20\nwait 1\nshot turned\nclick 184 119\nclick 190 130\nclick 175 105\nwait 1\nexpect-eval window.seen.length 0";
    let (report, _, _) = loopback_session(script, 14, |dir| {
        let shot = image::open(dir.join("turned.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        let green = shot.enumerate_pixels().filter(|(_, y, p)| *y >= top && near(p.0, [0x33, 0xbb, 0x33])).count();
        assert_eq!(green, 0, "the leaf was drawn");
        // Middle document point (260, 170), outside its frame.
        let p = shot.get_pixel(220, top + 198).0;
        assert!(near(p, [0xff, 0xcc, 0x00]), "the turned middle frame itself is drawn: {p:?}");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

/// Page -> local frame rotated a quarter -> cross-origin: the leaf is drawn
/// turned and a click reaches the point of it under the pointer.
#[test]
fn desktop_frame_inside_a_rotated_local_frame_is_drawn_turned_and_takes_a_click() {
    // The leaf's left half ends up on top; its point (50, 50) is at (190, 90).
    let script = "open $A/turned-local\nwait-load 20\nexpect-frames 1 20\nwait 1\nshot turned\nclick 190 90\nwait-eval window.seen.join() at:10,10";
    let (report, _, _) = loopback_session(script, 14, |dir| {
        let shot = image::open(dir.join("turned.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        let (a, b) = (shot.get_pixel(190, top + 90).0, shot.get_pixel(190, top + 190).0);
        assert!(reddish(a) && bluish(b), "turned halves are {a:?} {b:?}");
        let beside = shot.get_pixel(120, top + 140).0;
        assert!(near(beside, [0xff, 0xcc, 0x00]), "the local document around it is {beside:?}");
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}

/// Four documents, three of them in other processes than their owner: the
/// owner's dimmer reaches the leaf, and a click does too.
#[test]
fn desktop_three_cross_origin_levels_compose_and_take_a_click() {
    // The leaf is at (60, 60) in the page.
    let script = "open $A/chain3-owner\nwait-load 20\nexpect-frames 3 20\nwait 1\nshot chain3\nclick 110 90\nwait-eval window.seen.join() leaf:10,6";
    let (report, _, _) = loopback_session(script, 14, |dir| {
        let shot = image::open(dir.join("chain3.png")).unwrap().into_rgb8();
        let top = matte_top(&shot);
        for (x, y) in [(61, 61), (160, 110), (258, 158)] {
            let p = shot.get_pixel(x, top + y).0;
            assert!(near(p, [41, 150, 41]), "({x}, {y}) is {p:?}");
        }
    });
    assert!(report.lines().any(|line| line == "crashes: 0"), "{report}");
}
