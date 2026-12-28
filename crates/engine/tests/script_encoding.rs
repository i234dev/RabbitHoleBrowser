//! Classic script decoding across the loader, broker boundary and script host.
//! All responses are in memory. The broker records the exact hints it saw.
use rabbithole_engine::{Engine, Page, Viewport};
use rabbithole_engine::net::{
    BrokeredResponse, BrokeredSocket, Destination, FetchError, NetworkBroker,
    RedirectCheck, Request, Response, ResponseType, Url,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 420., height: 260. };
const JS: &str = "text/javascript";

#[derive(Default)]
struct Broker {
    scripts: Mutex<Vec<(String, Option<&'static str>)>>,
}

impl Broker {
    fn hints(&self, path: &str) -> Vec<Option<&'static str>> {
        let mut hints = self.scripts.lock().unwrap().iter()
            .filter_map(|(p, hint)| (p == path).then_some(*hint)).collect::<Vec<_>>();
        hints.sort();
        hints
    }
}

fn le(source: &str) -> Vec<u8> {
    source.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

impl NetworkBroker for Broker {
    fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        if req.dest == Destination::Script {
            self.scripts.lock().unwrap().push((req.url.path.clone(), req.script_encoding));
        }
        let (mime, body) = match req.url.path.as_str() {
            "/same.js" => (JS, "window.seen.push('é');".as_bytes().to_vec()),
            "/entry.js" => ("text/javascript; charset=windows-1252", "export default 'é'".as_bytes().to_vec()),
            "/element.json" => ("application/json", le("window.seen.push('element');")),
            "/header.js" => ("text/javascript; charset=UTF-16LE", le("window.seen.push('header');")),
            "/bom.js" => ("text/javascript; charset=UTF-8", le("\u{feff}window.seen.push('bom');")),
            "/dynamic.js" => (JS, le("window.dynamicLoaded = true;")),
            "/integrity.js" => (JS, le("window.invalidRan = true;")),
            _ => return Err(FetchError::Http(404)),
        };
        Ok(BrokeredResponse {
            peer: None,
            url: req.url.clone(), status: 200, reason: None,
            headers: vec![("content-type".into(), mime.into())],
            content_length: Some(body.len() as u64), kind: ResponseType::Basic,
            url_list: vec![req.url.clone()], opaque: false, raw_head: None, abort: None,
            body: Box::new(std::io::Cursor::new(body)),
        })
    }

    fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
    fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
        panic!("unexpected socket")
    }
}

fn setup() -> (Engine, Arc<Broker>) {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    engine.loader.defer_scripts = false;
    let broker = Arc::new(Broker::default());
    engine.loader.fetcher.network_broker = Some(broker.clone());
    (engine, broker)
}

fn url() -> Url { Url::parse_absolute("https://example.test/page").unwrap() }

fn wait(engine: &Engine, page: &mut Page, condition: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    while engine.eval_in_page(page, condition) != "true" {
        assert!(Instant::now() < until, "script did not complete: {condition}");
        let _ = engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn deferred_loader_separates_hints_and_preserves_module_utf8() {
    let (mut engine, broker) = setup();
    engine.loader.defer_scripts = true;
    let mut loaded = engine.loader.load_html(r#"
        <script charset=utf-8 src=/same.js></script>
        <script charset=" UTF8 " src=/same.js></script>
        <script charset=latin1 src=/same.js></script>
        <script charset=invalid src=/same.js></script>
        <script type=module charset=utf-16 src=/entry.js></script>
        <script charset=utf-16>window.inline = 'é'</script>
    "#, url(), VIEW);
    assert!(broker.scripts.lock().unwrap().is_empty());
    engine.loader.fetch_non_async_script_sources(&loaded.url, &mut loaded.scripts);
    assert_eq!(broker.hints("/same.js"), [None, Some("UTF-8"), Some("windows-1252")]);
    assert_eq!(broker.hints("/entry.js"), [None]);
    let scripts = &loaded.scripts;
    assert_eq!(scripts[0].source, "window.seen.push('é');");
    assert_eq!(scripts[1].source, scripts[0].source);
    assert_eq!(scripts[2].source, "window.seen.push('Ã©');");
    assert_eq!(scripts[3].source, scripts[0].source);
    assert_eq!(scripts[4].source, "export default 'é'");
    assert_eq!(scripts[5].script_encoding, None);
    assert_eq!(scripts[5].source, "window.inline = 'é'");
}

#[test]
fn classic_script_uses_bom_then_http_then_the_element() {
    let (mut engine, broker) = setup();
    let mut page = engine.load_html(r#"
        <script>window.seen = [];</script>
        <script charset=utf-16 src=/element.json></script>
        <script defer charset=windows-1252 src=/header.js></script>
        <script charset=utf-16be src=/bom.js></script>
    "#, url(), VIEW);
    assert_eq!(broker.hints("/element.json"), [Some("UTF-16LE")]);
    assert_eq!(broker.hints("/header.js"), [Some("windows-1252")]);
    assert_eq!(broker.hints("/bom.js"), [Some("UTF-16BE")]);
    assert_eq!(engine.eval_in_page(&mut page, "seen.join(',')"), "'element,bom,header'");
}

#[test]
fn async_scripts_sharing_a_url_only_share_matching_hints() {
    let (mut engine, broker) = setup();
    let mut page = engine.load_html(r#"
        <script>window.seen = [];</script>
        <script async charset=utf8 src=/same.js></script>
        <script async charset=latin1 src=/same.js></script>
        <script async charset=utf-8 src=/same.js></script>
    "#, url(), VIEW);
    wait(&engine, &mut page, "seen.length === 3");
    assert_eq!(broker.hints("/same.js"), [Some("UTF-8"), Some("windows-1252")]);
    assert_eq!(engine.eval_in_page(&mut page, "seen.sort().join(',')"), "'Ã©,é,é'");
}

#[test]
fn dynamic_scripts_snapshot_the_hint_and_keep_integrity_checks() {
    let (mut engine, broker) = setup();
    let mut page = engine.load_html(r#"<body><script>
        const s = document.createElement('script');
        s.src = '/dynamic.js';
        s.charset = 'utf-16';
        // SHA-256 of the response bytes, before UTF-16LE decoding.
        s.integrity = 'sha256-G+kELZKpmOIeihs+lf3duL7upBRS3r8fEcEwMOAqprM=';
        document.body.appendChild(s);
        s.charset = 'utf-8';
        const bad = document.createElement('script');
        bad.src = '/integrity.js';
        bad.charset = 'utf-16';
        bad.integrity = 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=';
        bad.onerror = () => window.rejected = true;
        document.body.appendChild(bad);
    </script>"#, url(), VIEW);
    wait(&engine, &mut page, "window.dynamicLoaded === true && window.rejected === true");
    assert_eq!(broker.hints("/dynamic.js"), [Some("UTF-16LE")]);
    assert_eq!(broker.hints("/integrity.js"), [Some("UTF-16LE")]);
    assert_eq!(engine.eval_in_page(&mut page, "typeof window.invalidRan"), "'undefined'");
}

#[test]
fn synchronous_blob_scripts_use_the_same_classic_decoder() {
    let (mut engine, broker) = setup();
    let mut page = engine.load_html(r#"<body><script>
        const source = 'window.blobLoaded = true;';
        const bytes = new Uint8Array(source.length * 2);
        for (let i = 0; i < source.length; ++i) bytes[2*i] = source.charCodeAt(i);
        const tag = document.createElement('script');
        tag.src = URL.createObjectURL(new Blob([bytes], {type: 'text/javascript'}));
        tag.charset = 'utf-16';
        document.body.appendChild(tag);
    </script>"#, url(), VIEW);
    wait(&engine, &mut page, "window.blobLoaded === true");
    assert!(broker.scripts.lock().unwrap().is_empty());
}
