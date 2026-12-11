#!/usr/bin/env python3
"""Local test server for the ad blocker (see docs/adblock.md).

Serves a first-party page on 127.0.0.1 that references ~100 third-party
resources (script, image, iframe, fetch) on ad/tracker host names taken from
EasyList/EasyPrivacy. Run the browser with
  RH_HOST_RESOLVER_RULES="MAP * 127.0.0.1"
so those names resolve to this server, which answers them after an artificial
delay with a sizeable body (imitating the network) and counts them.

  python3 serve.py [port] [delay_ms] [body_kb]
"""
import struct
import sys
import threading
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8089
DELAY = float(sys.argv[2]) / 1000 if len(sys.argv) > 2 else 0.08
BODY_KB = int(sys.argv[3]) if len(sys.argv) > 3 else 40

HOSTS = [
    "doubleclick.net", "googlesyndication.com", "google-analytics.com", "googletagmanager.com", "adnxs.com",
    "criteo.com", "taboola.com", "outbrain.com", "scorecardresearch.com", "quantserve.com", "hotjar.com",
    "amazon-adsystem.com", "adsrvr.org", "pubmatic.com", "rubiconproject.com", "openx.net", "casalemedia.com",
    "moatads.com", "chartbeat.com", "mixpanel.com", "adform.net", "bidswitch.net", "teads.tv", "smartadserver.com",
    "yieldmo.com",
]
PORT_SUFFIX = f":{PORT}"


def png(pad):
    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    raw = zlib.compress(b"\x00\xff\x00\x00\xff")
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0)) + chunk(b"IDAT", raw) + chunk(b"IEND", b"") + b"\0" * pad


def page():
    parts = ["<!doctype html><html><head><meta charset=utf-8><title>Blocker test page</title>",
             "<style>body{font:16px sans-serif;margin:20px}.ad_banner{background:#fc0;height:90px}.ad-slot{background:#f0c;height:60px}p{max-width:60em}</style>",
             "<script>window.__t=0;window.addEventListener('load',function(){window.__loadMs=Math.round(performance.now())})</script>"]
    for h in HOSTS:
        parts.append(f'<script src="http://{h}{PORT_SUFFIX}/ads/{h}.js"></script>')
    parts.append("</head><body><h1>First-party content</h1>")
    parts.append('<div class="ad_banner" id="b1">cosmetic: .ad_banner (generic, keyed by class)</div>')
    parts.append('<div class="ad-slot">cosmetic: .ad-slot</div>')
    parts.append("<p>" + "Normal article text. " * 40 + "</p><p>" + "More normal text. " * 40 + "</p>")
    for h in HOSTS:
        parts.append(f'<img src="http://{h}{PORT_SUFFIX}/pixel/{h}.png" width=1 height=1 alt="">')
    for h in HOSTS:
        parts.append(f'<iframe src="http://{h}{PORT_SUFFIX}/frame/{h}.html" width=1 height=1 style="border:0"></iframe>')
    parts.append("<script>var hosts=%r;hosts.forEach(function(h){fetch('http://'+h+'%s/collect/'+h+'?v=1').catch(function(){})});</script>" % (HOSTS, PORT_SUFFIX))
    parts.append('<p id="done">end of page</p></body></html>')
    return "".join(parts).encode()


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    stats = {"first": 0, "third": 0}
    lock = threading.Lock()

    def log_message(self, *a):
        pass

    def send(self, body, ctype):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        host = (self.headers.get("Host") or "").split(":")[0]
        if self.path == "/__stats":
            with self.lock:
                self.send(("first=%d third=%d\n" % (self.stats["first"], self.stats["third"])).encode(), "text/plain")
            return
        third = host not in ("127.0.0.1", "localhost")
        with self.lock:
            self.stats["third" if third else "first"] += 1
        if not third and self.path == "/dyn":
            # An ad element added by a script before `load`: hidden only if
            # the cosmetic sheet is recomputed at the load event.
            self.send(b"<!doctype html><title>dyn</title><style>.ad-wrapper{background:#f0c;height:60px}</style><p>before</p><script>var d=document.createElement('div');d.className='ad-wrapper';d.textContent='script-added .ad-wrapper';document.body.appendChild(d)</script><p>after</p>", "text/html")
        elif not third:
            self.send(page(), "text/html")
            return
        time.sleep(DELAY)
        pad = BODY_KB * 1024
        if self.path.startswith("/pixel/"):
            self.send(png(pad), "image/png")
        elif self.path.startswith("/frame/"):
            self.send(b"<!doctype html><title>x</title><!--" + b"x" * pad + b"--><p>frame</p>", "text/html")
        elif self.path.startswith("/collect/"):
            self.send(b'{"ok":1}' + b" " * pad, "application/json")
        else:
            self.send(b"/*" + b"x" * pad + b"*/window.__t=(window.__t||0)+1;", "application/javascript")


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
