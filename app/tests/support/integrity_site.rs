//! A loopback page whose scripts carry integrity metadata, and what of it
//! may run.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};

static REFUSED_FETCHES: AtomicUsize = AtomicUsize::new(0);

/// How often the server was asked for the script `sync-bad`, which the
/// browser may keep.
#[allow(dead_code)]
pub fn refused_fetches() -> usize {
    REFUSED_FETCHES.load(Ordering::SeqCst)
}

const PAGE: &str = r#"<!doctype html><script>
window.result = 'pending';
const ran = [], refused = [];
document.addEventListener('error', e => { if (e.target.id) refused.push(e.target.id); }, true);
onload = () => window.result = [ran.sort().join(), refused.sort().join()].join('|');
</script><script>document.getElementById("removed-later")?.removeAttribute("integrity")</script>
<script id="sync-good" src="/s/sync-good" integrity="sha256-hPz3fsN0CU9vnzpSq+6F0lp0OACpDr8QddyfHtDm0F8="></script>
<script id="sync-bad" src="/s/sync-bad" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8="></script>
<script id="defer-good" src="/s/defer-good" integrity="sha256-sfZghW4L8dDSFo3xHEiTHiLwO4uwDmwNXnfI23KbC1w=" defer></script>
<script id="defer-bad" src="/s/defer-bad" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8=" defer></script>
<script id="async-good" src="/s/async-good" integrity="sha256-UcKzspNvEqS8QVlAm5lo4xlXtZk1sA+sidRxIBnUqaE=" async></script>
<script id="async-bad" src="/s/async-bad" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8=" async></script>
<script id="module-good" src="/s/module-good" integrity="sha256-kSAeUqTs8Cv7cjVaTlMWl46snc7jb6yu+YJcBvZtkOI=" type="module"></script>
<script id="module-bad" src="/s/module-bad" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8=" type="module"></script>
<script id="strongest-good" src="/s/strongest-good" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8= sha512-jpFiKGSxyz+207ECLcYv+EzOQIfukbl8Apw4rJ+JBsk+XhtjevVLPhxlov5wfH5FxUUt/TW/2fwU16yaLOAhWA=="></script>
<script id="strongest-bad" src="/s/strongest-bad" integrity="sha256-wxpCYozhmmUNl7VdT2EwRS6E4x8TkjWQ2nqxXAY7gEI= sha512-Nal3m+o8HGqPgcygRR0y/8BkHRxE+cHEkdOKy/lgDzyjWAd2GyBWrAJrbUT4zUfTgNriMwFkNNUJrNI0vTzrvA=="></script>
<script id="unknown-algorithm" src="/s/unknown-algorithm" integrity="md5-abc"></script>
<script id="empty" src="/s/empty" integrity=""></script>
<script id="several" src="/s/several" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8= sha256-vtw8C9vAcr5tTPNIBBvJmFRWGICAJZz8y38BkVGfAmk="></script>
<script id="cross-cors" src="OTHER/s/cross-cors" integrity="sha256-2rR0sYDaOuu+uYPcFng8dGz1w/8YA7Xu9hnbj2LEDGk=" crossorigin></script>
<script id="cross-no-cors" src="OTHER/s/cross-no-cors" integrity="sha256-yCHghfQTtQlmojcB0cIPz/h/8PPKt7IPH1lDcEpfqo0="></script>
<script id="cross-refused-noacao" src="OTHER/s/cross-refused-noacao" integrity="sha256-nPG03DhPHjlcEAgJn3QSEbP685N/w5Qa8RQu108can0=" crossorigin></script>
<script id="back" src="/r/back" integrity="sha256-xg4QK/dVVeIxvQ+GS5z6wlw8V89tiQiPiXeKby/jQcA="></script>
<script id="spaces" src="/s/spaces" integrity="   "></script>
<script id="word" src="/s/word" integrity="foo"></script>
<script id="sha1-wrong" src="/s/sha1-wrong" integrity="sha1-AAAA"></script>
<script id="novalue" src="/s/novalue" integrity="sha256-"></script>
<script id="nodash" src="/s/nodash" integrity="sha256"></script>
<script id="junk-value" src="/s/junk-value" integrity="sha256-!!!!"></script>
<script id="upper-good" src="/s/upper-good" integrity="SHA256-UwdJfKVpDM3eUUSItDEq/N7uvaDdPqIezXmYbXUjyjs="></script>
<script id="upper-wrong" src="/s/upper-wrong" integrity="SHA256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8="></script>
<script id="options-good" src="/s/options-good" integrity="sha256-q/Wn8+oFOU7LxwmoSRe9vt0nzo61Q/uKcs9v3SPMWcQ=?x"></script>
<script id="strong-unknown" src="/s/strong-unknown" integrity="sha256-OQkMjBdt51yVGUAIG8As1E3BBW44X5FJTP/KktUdESE= sha1024-AAAA"></script>
<script id="good-among-malformed" src="/s/good-among-malformed" integrity="sha256-T28iujQsiDYzJ4urHKVOMU9/m1kvIpyEQKJByB6OU3U= sha512-!!!! sha384-"></script>
<script id="unknown-and-wrong" src="/s/unknown-and-wrong" integrity="md5-abc sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8="></script>
<script id="wrong-among-malformed" src="/s/wrong-among-malformed" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8= sha512-!!!!"></script>
<script id="short-value" src="/s/short-value" integrity="sha256-AAAA"></script>
<script id="removed-later" src="/s/removed-later" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8="></script>"#;

/// `window.result`: the scripts that ran, then those that got `error`.
pub const EXPECTED: &str = "async-good,cross-cors,defer-good,empty,good-among-malformed,junk-value,module-good,nodash,novalue,options-good,several,sha1-wrong,spaces,strong-unknown,strongest-good,sync-good,unknown-algorithm,upper-good,upper-wrong,word|async-bad,back,cross-no-cors,cross-refused-noacao,defer-bad,module-bad,removed-later,short-value,strongest-bad,sync-bad,unknown-and-wrong,wrong-among-malformed";

/// Scripts of two origins under a policy that lists one origin and a hash.
const POLICY: &str = "script-src 'nonce-page' 'self' 'sha256-YaiohKMKJbCsS0WOgSZN9cvfn2wjXOpc0RyiWyrx6pk='";
const POLICY_PAGE: &str = r#"<!doctype html><script nonce="page">
window.result = 'pending';
const ran = [], refused = [];
document.addEventListener('error', e => { if (e.target.id) refused.push(e.target.id); }, true);
onload = () => window.result = [ran.sort().join(), refused.sort().join()].join('|');
</script>
<script id="own" src="/s/own"></script>
<script id="listed" src="OTHER/s/listed" integrity="sha256-YaiohKMKJbCsS0WOgSZN9cvfn2wjXOpc0RyiWyrx6pk=" crossorigin></script>
<script id="unlisted" src="OTHER/s/unlisted" integrity="sha256-ERjzEFIYiTMIvt2MK1fLygBu2rX21AQPYXEU9b7D2cI=" crossorigin></script>
<script id="no-metadata" src="OTHER/s/no-metadata" crossorigin></script>
<script id="keyword" src="OTHER/s/keyword" integrity="self" crossorigin></script>
<script id="upper" src="OTHER/s/upper" integrity="SHA256-YaiohKMKJbCsS0WOgSZN9cvfn2wjXOpc0RyiWyrx6pk=" crossorigin></script>"#;

/// `window.result` of the page with the policy.
#[allow(dead_code)]
pub const POLICY_EXPECTED: &str = "listed,own|keyword,no-metadata,unlisted,upper";

/// [`start`], for the page with the policy.
#[allow(dead_code)]
pub fn start_with_policy() -> String {
    start() + "policy"
}

/// Serve the page at the returned URL; its `OTHER` scripts come from a
/// second origin, which `back` goes through on its way to this one.
pub fn start() -> String {
    let far = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = format!("http://{}", far.local_addr().unwrap());
    let near = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", near.local_addr().unwrap());
    let own = url.clone();
    for listener in [near, far] {
        let (other, own) = (other.clone(), own.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (other, own) = (other.clone(), own.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 && !line.ends_with("\r\n\r\n") && line != "\r\n" {}
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    if let Some(to) = match path {
                        "/r/back" => Some(format!("{other}/r/there")),
                        "/r/there" => Some(format!("{own}s/back")),
                        _ => None,
                    } {
                        let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    let policy = format!("Content-Security-Policy: {POLICY}\r\n");
                    let (kind, extra, body) = match path.strip_prefix("/s/") {
                        Some(name) => {
                            if name == "sync-bad" {
                                REFUSED_FETCHES.fetch_add(1, Ordering::SeqCst);
                            }
                            let acao = if name.ends_with("noacao") { "" } else { "Access-Control-Allow-Origin: *\r\n" };
                            ("text/javascript", acao, format!("ran.push(\"{name}\");"))
                        }
                        None if path == "/policy" => ("text/html", policy.as_str(), POLICY_PAGE.replace("OTHER", &other)),
                        None => ("text/html", "", PAGE.replace("OTHER", &other)),
                    };
                    let cache = if kind == "text/html" { "no-store" } else { "max-age=600" };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Cache-Control: {cache}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
    }
    url
}
