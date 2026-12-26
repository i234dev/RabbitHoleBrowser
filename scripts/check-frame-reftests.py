#!/usr/bin/env python3
"""Run web-platform-tests reftests in the real browser, frames of other sites
in their own renderer processes.

    python3 scripts/check-frame-reftests.py --browser target/release/rabbithole \\
        --wpt ~/suites/wpt [--out DIR] [--list FILE] [TEST ...]

The engine's reftest runner renders everything in one process; this one goes
through `rabbithole ui-session`. TEST is a path below the WPT checkout. The
checkout is served on loopback with its `{{...}}` substitutions (localhost and
alt.localhost are two sites). Test and reference are loaded in sessions of
their own and their page areas compared, within `<meta name=fuzzy>`, for
`rel=match` or `rel=mismatch`. A test with a frame of another site fails when
that frame did not run in a process of its own and paint. No window is opened.
Exit status 1 when a test does not pass.
"""
import argparse, os, re, socket, struct, subprocess, sys, tempfile, threading, zlib
from html.parser import HTMLParser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urljoin, urlsplit

TYPES = {'.html': 'text/html', '.htm': 'text/html', '.xht': 'application/xhtml+xml', '.xhtml': 'application/xhtml+xml',
         '.svg': 'image/svg+xml', '.xml': 'application/xml', '.js': 'text/javascript', '.css': 'text/css',
         '.png': 'image/png', '.jpg': 'image/jpeg', '.gif': 'image/gif', '.webp': 'image/webp', '.ttf': 'font/ttf',
         '.otf': 'font/otf', '.woff': 'font/woff', '.woff2': 'font/woff2', '.json': 'application/json', '.txt': 'text/plain'}


# ---------------------------------------------------------------- the server

class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def substitute(self, text):
        url, ports = urlsplit(self.path), self.server.ports
        host = self.headers.get('Host') or f'localhost:{self.server.server_port}'

        def value(match):
            expr = match.group(1).strip()
            head = re.split(r'[\[(]', expr)[0]
            args = [a.strip('\'"') for a in re.findall(r'\[([^\]]*)\]', expr)] + ['', '']
            if head == 'host':
                return 'localhost'
            if head == 'domains':
                return f'{args[0]}.localhost' if args[0] else 'localhost'
            if head == 'hosts':
                base = 'alt.localhost' if args[0] == 'alt' else 'localhost'
                return f'{args[1]}.{base}' if args[1] else base
            if head == 'ports':
                return str(ports[1 if args[1] == '1' else 0])
            if head == 'location':
                query = '?' + url.query if url.query else ''
                return {'scheme': 'http', 'host': host, 'hostname': host.rsplit(':', 1)[0], 'port': str(self.server.server_port),
                        'path': url.path, 'pathname': url.path, 'query': query, 'server': f'http://{host}',
                        'href': f'http://{host}{url.path}{query}'}.get(args[0], match.group(0))
            if head == 'GET':
                return parse_qs(url.query).get(args[0], [''])[0]
            return match.group(0)

        return re.sub(r'\{\{(.*?)\}\}', value, text)

    def do_GET(self):
        root = self.server.root
        parts = [p for p in unquote(urlsplit(self.path).path).split('/') if p]
        status, body, headers = 404, b'not found', [('Content-Type', 'text/plain')]
        file = root.joinpath(*parts)
        if '..' not in parts and file.is_file():
            status, body = 200, file.read_bytes()
            headers = [('Content-Type', TYPES.get(file.suffix.lower(), 'application/octet-stream'))]
            sub = '.sub.' in file.name
            for side in (file.parent / '__dir__.headers', file.with_name(file.name + '.headers')):
                if side.is_file():
                    for line in side.read_text(errors='replace').splitlines():
                        name, colon, value = line.partition(':')
                        if colon and name.strip():
                            if name.strip().lower() == 'content-type':
                                headers = [h for h in headers if h[0].lower() != 'content-type']
                            headers.append((name.strip(), self.substitute(value.strip()) if sub else value.strip()))
            if sub:
                body = self.substitute(body.decode('utf-8', 'surrogateescape')).encode('utf-8', 'surrogateescape')
        elif self.path in self.server.extra_pages:
            status, body, headers = 200, self.server.extra_pages[self.path].encode(), [('Content-Type', 'text/html; charset=utf-8')]
        self.send_response(status)
        for name, value in headers + [('Content-Length', str(len(body))), ('Cache-Control', 'no-store'),
                                      ('Access-Control-Allow-Origin', '*')]:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)


class Server(ThreadingHTTPServer):
    # (Python's default of 5 waiting connections refuses some of a page's frames.)
    request_queue_size = 128


class Server6(Server):
    address_family = socket.AF_INET6


def serve(root, extra_pages=None):
    """Serve `root` on two ports of both loopback addresses; returns them."""
    servers = []
    for _ in range(2):
        four = Server(('127.0.0.1', 0), Handler)
        servers.append(four)
        try:
            servers.append(Server6(('::1', four.server_port), Handler))
        except OSError:
            pass
    ports = sorted({s.server_port for s in servers})
    for server in servers:
        server.root, server.ports, server.extra_pages = root, ports, extra_pages or {}
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
    return ports


# ---------------------------------------------------------------- the pages

class Meta(HTMLParser):
    def __init__(self, text):
        super().__init__()
        self.references, self.fuzzy, self.frames = [], [], []
        self.feed(text)

    def handle_starttag(self, tag, attrs):
        a = {k: v or '' for k, v in attrs}
        if tag == 'link' and a.get('rel', '').strip().lower() in ('match', 'mismatch'):
            self.references.append((a.get('href', '').strip(), a['rel'].strip().lower() == 'mismatch'))
        elif tag == 'meta' and a.get('name', '').lower() == 'fuzzy':
            self.fuzzy.append(parse_fuzzy(a.get('content', '')))
        elif tag == 'iframe':
            self.frames.append(a.get('src', ''))


def parse_fuzzy(content):
    """`[url:]maxDifference=a-b;totalPixels=c-d` -> (url, range, range)."""
    url, content = None, content.strip()
    head, colon, rest = content.partition(':')
    if colon and '=' not in head and ';' not in head and not re.fullmatch(r'[\d-]*', head):
        url, content = head.strip(), rest
    ranges = {'maxdifference': (0, 0), 'totalpixels': (0, 0)}
    for i, part in enumerate(content.split(';')):
        name, eq, value = part.partition('=')
        if not eq:
            name, value = ('maxdifference' if i == 0 else 'totalpixels'), part
        low, dash, high = value.strip().partition('-')
        ranges[name.strip().lower()] = (int(low), int(high if dash else low))
    return url, ranges['maxdifference'], ranges['totalpixels']


# ---------------------------------------------------------------- pictures

def read_png(path):
    """An 8-bit RGB or RGBA, non-interlaced PNG -> (width, height, RGB bytes)."""
    data = Path(path).read_bytes()
    pos, idat = 8, b''
    while pos < len(data):
        size, kind = struct.unpack('>I4s', data[pos:pos + 8])
        chunk = data[pos + 8:pos + 8 + size]
        if kind == b'IHDR':
            width, height, depth, colour, _, _, interlace = struct.unpack('>IIBBBBB', chunk)
            assert depth == 8 and colour in (2, 6) and not interlace, 'unexpected PNG kind'
            bpp = 3 if colour == 2 else 4
        elif kind == b'IDAT':
            idat += chunk
        pos += 12 + size
    raw, stride = zlib.decompress(idat), width * bpp
    prior, rows = bytearray(stride), []
    for y in range(height):
        start = y * (stride + 1)
        kind, row = raw[start], bytearray(raw[start + 1:start + 1 + stride])
        if kind == 1:
            for i in range(bpp, stride):
                row[i] = (row[i] + row[i - bpp]) & 255
        elif kind == 2:
            row = bytearray((a + b) & 255 for a, b in zip(row, prior))
        elif kind == 3:
            for i in range(stride):
                row[i] = (row[i] + ((row[i - bpp] if i >= bpp else 0) + prior[i]) // 2) & 255
        elif kind == 4:
            for i in range(stride):
                a, b, c = (row[i - bpp] if i >= bpp else 0), prior[i], (prior[i - bpp] if i >= bpp else 0)
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                row[i] = (row[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        prior = row
        rows.append(bytes(row))
    pixels = b''.join(rows)
    if bpp == 4:
        rgb = bytearray(width * height * 3)
        for channel in range(3):
            rgb[channel::3] = pixels[channel::4]
        pixels = bytes(rgb)
    return width, height, pixels


def compare(a, b):
    """(differing pixels, largest channel difference) of two pictures."""
    if a[:2] != b[:2]:
        raise ValueError(f'sizes differ: {a[:2]} and {b[:2]}')
    pixels, largest, stride = 0, 0, a[0] * 3
    for row in range(a[1]):
        left, right = a[2][row * stride:(row + 1) * stride], b[2][row * stride:(row + 1) * stride]
        if left == right:
            continue
        for i in range(0, stride, 3):
            delta = max(abs(left[i + c] - right[i + c]) for c in range(3))
            if delta:
                pixels, largest = pixels + 1, max(largest, delta)
    return pixels, largest


# ---------------------------------------------------------------- sessions

def session(browser, url, shot, out, frames, settle):
    """Load `url` in the app and write its page area as `out/shot.png`.
    With `frames`, that many frames must run in processes of their own and
    have painted. Returns (picture, the frames' lines of the output)."""
    painted = [f'expect-frames {frames} 30'] if frames else []
    lines = [f'open {url}', 'wait-load 30', *painted,
             "wait-eval document.documentElement.classList.contains('reftest-wait') false",
             f'wait {settle}', *painted, f'page-shot {shot}']
    script = out / f'{shot}.session'
    script.write_text('\n'.join(lines) + '\n')
    picture = out / f'{shot}.png'
    picture.unlink(missing_ok=True)
    run = subprocess.run([str(browser), 'ui-session', str(script), '--shots', str(out)], capture_output=True, text=True,
                         timeout=240, env=dict(os.environ, RH_AUDIO='null'))
    (out / f'{shot}.log').write_text(run.stdout + run.stderr)
    failed = [l for l in run.stdout.splitlines() if re.match(r'\[\d+\] FAIL ', l)]
    if failed or run.returncode or not picture.is_file():
        raise RuntimeError(failed[0] if failed else f'exit {run.returncode}: {run.stderr.strip()[-300:]}')
    return read_png(picture), sorted({l.strip() for l in run.stdout.splitlines() if 'isolated-frame' in l})


def run_test(args, port, test, out):
    text = (args.wpt / urlsplit(test).path).read_text(errors='replace')
    # The addresses in a `.sub.` file are those after substitution.
    text = text.replace('{{hosts[alt][]}}', 'alt.localhost').replace('{{ports[http][0]}}', str(port))
    meta = Meta(text)
    if not meta.references:
        return 'ERROR', 'no reference'
    base = f'http://localhost:{port}/{test}'
    remote = sum(1 for src in meta.frames if src and urlsplit(urljoin(base, src)).hostname != 'localhost')
    picture, processes = session(args.browser, base, 'test', out, remote, args.settle)
    matched, failures, notes = False, [], []
    for n, (href, mismatch) in enumerate(meta.references):
        address = urljoin(base, href)
        reference, _ = session(args.browser, address, f'ref{n}', out, 0, args.settle)
        pixels, largest = compare(picture, reference)
        fuzzy = next((f for f in meta.fuzzy if f[0] and urljoin(base, f[0]) == address), None) or \
            next((f for f in meta.fuzzy if not f[0]), None)
        equal = pixels == 0 or bool(fuzzy and fuzzy[1][0] <= largest <= fuzzy[1][1] and fuzzy[2][0] <= pixels <= fuzzy[2][1])
        note = f"{'mismatch' if mismatch else 'match'} {pixels}px maxdiff {largest} of {picture[0]}x{picture[1]}"
        notes.append(note)
        if not mismatch:
            matched = matched or equal
        elif equal:
            failures.append(note)
    if any(not m for _, m in meta.references) and not matched:
        failures.append('no matching reference')
    isolation = f'{remote} frame(s) in own process [{"; ".join(processes)}]' if remote else 'no frame of another site'
    return ('FAIL' if failures else 'PASS'), f"{', '.join(notes)}; {isolation}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--browser', required=True, type=Path)
    parser.add_argument('--wpt', required=True, type=Path)
    parser.add_argument('--out', type=Path, help='keep sessions, logs and pictures here')
    parser.add_argument('--list', type=Path, help='file with one test path per line')
    parser.add_argument('--settle', type=float, default=2.0, help='seconds between the page being ready and its picture')
    parser.add_argument('tests', nargs='*')
    args = parser.parse_args()
    args.browser, args.wpt = args.browser.expanduser().resolve(), args.wpt.expanduser().resolve()
    tests = list(args.tests)
    if args.list:
        tests += [l.strip() for l in args.list.read_text().splitlines() if l.strip() and not l.startswith('#')]
    if not tests:
        parser.error('no tests')
    port = serve(args.wpt)[0]
    passed = 0
    with tempfile.TemporaryDirectory() as scratch:
        base = (args.out or Path(scratch)).resolve()
        for test in tests:
            test = test.lstrip('/')
            out = base / re.sub(r'[^\w.-]', '_', test)
            out.mkdir(parents=True, exist_ok=True)
            try:
                status, detail = run_test(args, port, test, out)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                status, detail = 'ERROR', str(error).replace('\n', ' ')
            passed += status == 'PASS'
            print(f'{status}\t{test}\t{detail}', flush=True)
    print(f'{passed}/{len(tests)} passed')
    sys.exit(0 if passed == len(tests) else 1)


if __name__ == '__main__':
    main()
