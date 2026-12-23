//! A loopback page whose scripts carry integrity metadata, and what of it
//! may run.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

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
<script id="removed-later" src="/s/removed-later" integrity="sha256-l92mPivTKhSfG/oivl96azmw7USbTKcipqy3mzkj1H8="></script>"#;

/// `window.result`: the scripts that ran, then those that got `error`.
pub const EXPECTED: &str = "async-good,cross-cors,defer-good,empty,module-good,several,strongest-good,sync-good,unknown-algorithm|async-bad,back,cross-no-cors,cross-refused-noacao,defer-bad,module-bad,removed-later,strongest-bad,sync-bad";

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
                    let (kind, extra, body) = match path.strip_prefix("/s/") {
                        Some(name) => {
                            let acao = if name.ends_with("noacao") { "" } else { "Access-Control-Allow-Origin: *\r\n" };
                            ("text/javascript", acao, format!("ran.push(\"{name}\");"))
                        }
                        None => ("text/html", "", PAGE.replace("OTHER", &other)),
                    };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                });
            }
        });
    }
    url
}
