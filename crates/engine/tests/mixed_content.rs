//! What an https page asks for with an http address: images and media go to
//! https, and nothing is ever asked for in clear.

use rabbithole_engine::net::{transport, Url};
use rabbithole_engine::{Engine, Page, Viewport};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 400.0, height: 300.0 };

/// A host that is not trustworthy by itself, unlike `localhost`. It answers
/// nothing: only how it was called counts.
struct Host {
    port: u16,
    /// For each connection, whether it began a TLS handshake.
    calls: Arc<Mutex<Vec<bool>>>,
}

fn host() -> Host {
    let _ = transport::install_test_hosts(&["mixed.test"]);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = Host { port: listener.local_addr().unwrap().port(), calls: Arc::default() };
    let calls = host.calls.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
            let mut first = [0u8; 1];
            if stream.read_exact(&mut first).is_ok() {
                calls.lock().unwrap().push(first[0] == 0x16);
            }
        }
    });
    host
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Call {
    Secure,
    Clear,
    None,
}
use Call::{None as NoCall, Secure};

/// Loads `html` in an https page, `H` being the insecure address of the host:
/// how the host was called, and the violations the page heard of.
fn load(prefetch: bool, policy: &str, html: &str) -> (Call, String) {
    let host = host();
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.prefetch_images = prefetch;
    let meta = if policy.is_empty() { String::new() } else { format!("<meta http-equiv=Content-Security-Policy content=\"{policy}\">") };
    let html = html.replace('H', &format!("http://mixed.test:{}", host.port));
    let html = format!("<!doctype html><script>var told = []; addEventListener('securitypolicyviolation', v => told.push(v.effectiveDirective + ' ' + v.blockedURI.split(':')[0]));</script>{meta}<body>{html}");
    let mut page: Page = e.load_html(&html, Url::parse_absolute("https://secure.test/page").unwrap(), VIEW);
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end && host.calls.lock().unwrap().is_empty() {
        e.settle_for_snapshot(&mut page, Duration::from_millis(50));
        e.snapshot(&mut page);
        std::thread::sleep(Duration::from_millis(5));
    }
    e.settle_for_snapshot(&mut page, Duration::from_millis(50));
    let calls = host.calls.lock().unwrap().clone();
    let call = if calls.contains(&false) { Call::Clear } else if calls.is_empty() { Call::None } else { Call::Secure };
    let told = e.eval_in_page(&mut page, "told.join()").trim_matches('\'').to_string();
    (call, told)
}

#[test]
fn a_policy_is_asked_about_the_address_that_is_used() {
    for (html, directive) in [("<img src=H/i.png>", "img-src"), ("<video poster=H/i.png></video>", "img-src"), ("<audio src=H/a.wav preload=auto></audio>", "media-src"), ("<video src=H/v.mp4 preload=auto></video>", "media-src")] {
        for prefetch in [true, false] {
            for (sources, call) in [("", Secure), ("https:", Secure), ("https://mixed.test:*", Secure), ("'self'", NoCall), ("https://other.test", NoCall)] {
                let policy = if sources.is_empty() { String::new() } else { format!("{directive} {sources}") };
                let got = load(prefetch, &policy, html);
                // (The report names the address as the page wrote it.)
                let told = if call == NoCall { format!("{directive} http") } else { String::new() };
                assert!(got.1.split(',').all(|v| v == told), "prefetch {prefetch}: {policy}: {html}: {got:?}");
                if !(prefetch && directive == "img-src") {
                    assert_eq!(got.0, call, "{policy}: {html}");
                }
                assert_ne!(got.0, Call::Clear, "{policy}: {html}");
            }
        }
    }
}

#[test]
fn a_frame_of_a_secure_page_asks_for_nothing_in_clear() {
    for element in ["<img src=H/i.png>", "<audio src=H/a.wav preload=auto></audio>", "<video src=H/v.mp4 preload=auto></video>"] {
        for frame in ["<iframe src=\"data:text/html,E\"></iframe>", "<iframe srcdoc=\"E\"></iframe>", "<iframe sandbox=allow-scripts srcdoc=\"E\"></iframe>"] {
            assert_eq!(load(false, "", &frame.replace('E', element)).0, Secure, "{frame}: {element}");
        }
    }
}

#[test]
fn an_insecure_address_of_a_set_is_not_asked_for() {
    for prefetch in [true, false] {
        for (html, call) in [
            ("<img srcset=H/i.png>", NoCall),
            ("<img srcset='H/i.png 1x' src=H/j.png>", NoCall),
            ("<picture><source srcset=H/i.png><img></picture>", NoCall),
            ("<picture><img src=H/i.png></picture>", NoCall),
            ("<span><img src=H/i.png></span>", Secure),
        ] {
            assert_eq!(load(prefetch, "", html).0, call, "prefetch {prefetch}: {html}");
        }
    }
}

/// The images of a sheet go by the same rules as those of an element.
#[test]
fn a_policy_is_asked_about_the_address_that_an_image_of_a_sheet_uses() {
    for style in ["#a { background: url(H/i.png) }", "#a::before { display: block; content: url(H/i.png) }"] {
        for prefetch in [true, false] {
            for (sources, call) in [("https:", Secure), ("'self'", NoCall)] {
                let got = load(prefetch, &format!("img-src {sources}"), &format!("<style>{style}</style><div id=a>x</div>"));
                assert_eq!(got, (call, if call == NoCall { "img-src http".into() } else { String::new() }), "prefetch {prefetch}: {sources}: {style}");
            }
        }
    }
}
