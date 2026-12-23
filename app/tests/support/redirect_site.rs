//! A loopback site whose `/r/*` paths redirect to another origin, with the
//! pages that use them.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// `connect-src`, `script-src` and `worker-src` allow only the site itself.
const POLICY: &str = "default-src 'self' 'unsafe-inline'; report-uri /report";

/// Every way of making a request whose redirect the policy refuses. The
/// result lists the URLs violations name, then what else script was told.
const VIOLATIONS: &str = r#"<!doctype html><script>
window.result = 'pending';
const blocked = [], told = [], observed = [];
const own = u => u.replace(location.origin, '');
document.addEventListener('securitypolicyviolation', e => { blocked.push(own(e.blockedURI)); done(); });
new ReportingObserver(list => { for (const r of list) observed.push(own(r.body.blockedURL)); done(); }, { types: ['csp-violation'] }).observe();
function fail(name, message) { told.push(name + ':' + own(String(message))); done(); }
function done() {
  if (blocked.length < 7 || observed.length < 7 || told.length < 7) return;
  window.result = [blocked.sort().join(','), observed.sort().join(','), told.sort().join(',')].join('|').replace(/ /g, '_');
}
onload = () => {
  fetch('/r/fetch').catch(e => fail('fetch', e.message));
  const x = new XMLHttpRequest(); x.open('GET', '/r/xhr'); x.onerror = () => fail('xhr', x.statusText + x.responseURL); x.send();
  const s = new XMLHttpRequest(); s.open('GET', '/r/sync', false); try { s.send(); } catch (e) { fail('sync', e.name); }
  const el = document.createElement('script'); el.src = '/r/script'; el.onerror = () => fail('script', ''); document.head.appendChild(el);
  import('/r/import').catch(e => fail('import', e.message));
  new OfflineAudioContext(1, 128, 44100).audioWorklet.addModule('/r/worklet').catch(e => fail('worklet', e.name));
  const w = new Worker('/worker.js', { type: 'module' }); w.onerror = e => { e.preventDefault(); fail('worker', ''); };
};
</script>"#;

/// Requests the engine's loader makes for markup. The result lists what
/// violations named, then the events of the elements.
const ELEMENTS: &str = r#"<!doctype html><script>
window.result = 'pending';
const blocked = [], events = [];
const own = u => String(u).replace(location.origin, '');
document.addEventListener('securitypolicyviolation', e => blocked.push(own(e.blockedURI)));
for (const type of ['load', 'error']) document.addEventListener(type, e => {
  if (e.target.localName) events.push(e.target.localName + ':' + type + ':' + (e.message || ''));
}, true);
onload = () => setTimeout(() => window.result = [blocked.sort(), events.sort(), Array.from(document.styleSheets, s => own(s.href))].join('|'));
</script><link rel=stylesheet href="/r/link"><link rel=preload as=style href="/r/preload"><style>@import '/r/import';
@font-face { font-family: f; src: url(/r/font) } body { font-family: f }</style><body>x<img src="/r/img"><iframe src="/r/frame"></iframe><script src="/r/markup"></script>"#;

/// The requests `/violations` does not make. The result lists the URLs
/// violations named, then what script was told.
const OTHERS: &str = r#"<!doctype html><script>
window.result = 'pending';
const blocked = [], told = [];
const own = u => u.replace(location.origin, '');
document.addEventListener('securitypolicyviolation', e => { blocked.push(own(e.blockedURI)); done(); });
function fail(name, message) { told.push(name + ':' + own(String(message ?? ''))); done(); }
function done() {
  if (told.length < 4) return;
  window.result = [blocked.sort().join(','), told.sort().join(',')].join('|').replace(/ /g, '_');
}
onload = () => {
  const ws = new WebSocket(location.origin.replace('http', 'ws') + '/r/socket'); ws.onerror = e => fail('socket', e.message);
  const es = new EventSource('/r/events'); es.onerror = e => { es.close(); fail('events', e.message); };
  const media = new Audio('/r/media'); media.onerror = () => fail('media', media.error.message);
  new Worker('/imports.js').onmessage = e => fail('imports', e.data);
};
</script>"#;

/// Requests of a page a service worker controls but leaves to the network.
const CONTROLLED: &str = r#"<!doctype html><script>
window.result = 'pending';
const blocked = [], told = [];
const own = u => u.replace(location.origin, '');
document.addEventListener('securitypolicyviolation', e => { blocked.push(own(e.blockedURI)); done(); });
function fail(name, message) { told.push(name + ':' + own(String(message))); done(); }
function done() {
  if (blocked.length < 2 || told.length < 2) return;
  window.result = [blocked.sort().join(','), told.sort().join(',')].join('|').replace(/ /g, '_');
}
onload = async () => {
  const controlled = new Promise(r => navigator.serviceWorker.oncontrollerchange = r);
  await navigator.serviceWorker.register('/sw.js');
  if (!navigator.serviceWorker.controller) await controlled;
  fetch('/r/fetch').then(() => fail('fetch', 'loaded'), e => fail('fetch', e.message));
  const x = new XMLHttpRequest(); x.open('GET', '/r/xhr'); x.onload = () => fail('xhr', 'loaded'); x.onerror = () => fail('xhr', x.statusText + x.responseURL); x.send();
};
</script>"#;

const CONTROLLER: &str = "onactivate = e => e.waitUntil(clients.claim()); oninstall = () => skipWaiting(); onfetch = () => {};";

/// Failures that have nothing to do with a policy; `OTHER` is the other origin.
const ERRORS: &str = r#"<!doctype html><script>
window.result = 'pending';
const messages = url => fetch(url.url, url).then(() => 'loaded', e => e.message);
const xhr = url => { const x = new XMLHttpRequest(); x.open('GET', url, false); try { x.send(); return 'loaded'; } catch (e) { return e.message; } };
Promise.all([
  messages({ url: '/r/mode', redirect: 'error' }),
  messages({ url: '/r/cors' }),
  messages({ url: 'OTHER/acao' }),
]).then(all => window.result = all.concat(xhr('/r/cors')).join('|').replace(/ /g, '_'));
</script>"#;

#[derive(Clone)]
pub struct Site {
    pub origin: String,
    /// The request lines and bodies of the reports received.
    pub reports: Arc<Mutex<Vec<String>>>,
}

/// Serve the site; its redirects go to the same listener under the name
/// `target_host` (`127.0.0.1` on a second port: same site; `localhost`:
/// another site).
pub fn start(target_host: &str) -> Site {
    let far = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = format!("http://{target_host}:{}", far.local_addr().unwrap().port());
    let near = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = Site { origin: format!("http://{}", near.local_addr().unwrap()), reports: Arc::default() };
    for listener in [near, far] {
        let (other, reports) = (other.clone(), site.reports.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (other, reports) = (other.clone(), reports.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((_, v)) = line.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut sent = vec![0; length];
                    let _ = reader.read_exact(&mut sent);
                    let path = first.split_whitespace().nth(1).unwrap_or("/").split('?').next().unwrap().to_string();
                    let (mut status, mut kind, mut extra, mut body) = ("200 OK", "text/plain", String::new(), String::new());
                    match path.as_str() {
                        "/violations" => (kind, extra, body) = ("text/html", format!("Content-Security-Policy: {POLICY}\r\n"), VIOLATIONS.to_string()),
                        "/elements" => (kind, extra, body) = ("text/html", format!("Content-Security-Policy: {POLICY}\r\n"), ELEMENTS.to_string()),
                        "/errors" => (kind, body) = ("text/html", ERRORS.replace("OTHER", &other)),
                        "/others" => (kind, extra, body) = ("text/html", format!("Content-Security-Policy: {POLICY}\r\n"), OTHERS.to_string()),
                        "/controlled" => (kind, extra, body) = ("text/html", format!("Content-Security-Policy: {POLICY}\r\n"), CONTROLLED.to_string()),
                        "/sw.js" => (kind, body) = ("text/javascript", CONTROLLER.to_string()),
                        "/imports.js" => (kind, extra, body) = ("text/javascript", format!("Content-Security-Policy: {POLICY}\r\n"), "try { importScripts('/r/imports'); postMessage('loaded'); } catch (e) { postMessage(e.name); }".to_string()),
                        "/worker.js" => (kind, body) = ("text/javascript", "import '/r/dep';".to_string()),
                        "/report" => reports.lock().unwrap().push(String::from_utf8_lossy(&sent).into_owned()),
                        "/acao" => extra = "Access-Control-Allow-Origin: http://secret.example.test\r\n".to_string(),
                        p if p.starts_with("/r/") => (status, extra) = ("302 Found", format!("Location: {other}/secret{}?token=secret\r\n", &p[2..])),
                        _ => (kind, extra) = ("text/javascript", "Access-Control-Allow-Origin: http://secret.example.test\r\n".to_string()),
                    }
                    let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
    }
    site
}

/// `window.result` of `/violations` when nothing names a redirect target.
pub fn expected_violations() -> String {
    const URLS: &str = "/r/dep,/r/fetch,/r/import,/r/script,/r/sync,/r/worklet,/r/xhr";
    const TOLD: &str = "fetch:Failed to fetch,import:Refused to load the module '/r/import' because it violates the Content Security Policy,script:,sync:NetworkError,worker:,worklet:AbortError,xhr:";
    format!("{URLS}|{URLS}|{TOLD}").replace(' ', "_")
}

/// `window.result` of `/others` and of `/controlled`.
pub const EXPECTED_OTHERS: &str = "|events:,imports:NetworkError,media:MEDIA_ELEMENT_ERROR:_Could_not_load_the_media_resource,socket:";
pub const EXPECTED_CONTROLLED: &str = "/r/fetch,/r/xhr|fetch:Failed_to_fetch,xhr:";

/// `window.result` of `/errors`.
pub const EXPECTED_ERRORS: &str = "Failed_to_fetch|Failed_to_fetch|Failed_to_fetch|XMLHttpRequest_did_not_receive_a_response";

impl Site {
    /// The `count` reports name a URL of the site and none a redirect target.
    pub fn assert_reports(&self, count: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while self.reports.lock().unwrap().len() < count && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reports = self.reports.lock().unwrap();
        assert_eq!(reports.len(), count, "{reports:?}");
        for report in reports.iter() {
            assert!(report.contains(&format!("\"blocked-uri\":\"{}/r/", self.origin)) && !report.contains("secret"), "{report}");
        }
    }
}
