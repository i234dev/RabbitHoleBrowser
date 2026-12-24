#!/usr/bin/env python3
"""Sign in through three sites, in a built browser or on a phone.

    python3 scripts/check-sign-in.py --browser target/release/rabbithole
    python3 scripts/check-sign-in.py --phone SERIAL [--package dev.i234.rabbithole]

An application (app.localhost) sends the user to an access page
(access.localhost), that one to a provider (id.localhost); the way leads back
over the same sites to the application, which must end with its session. All
cases of app/tests/sign_in.rs, with the same pages, against a server of our
own on the loopback. The phone needs USB debugging and the screen on.
"""
import argparse, json, os, re, subprocess, sys, tempfile, threading, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

PAGES = (Path(__file__).resolve().parent.parent / 'app/tests/support/sign_in.html').read_text(encoding='utf-8')
VERIFIER = 8600
SW = ("oninstall = () => skipWaiting(); onactivate = e => e.waitUntil(clients.claim());\n"
      "onfetch = e => { if (e.request.mode === 'navigate') e.respondWith(fetch(e.request)); };")
CASES = [dict(worker=worker, login=login, code=code, nav=nav, open=way)
         for way in ('same', 'popup') for worker in ('none', 'id', 'both', 'app') for login in ('post', 'get')
         for code in (302, 303, 307) for nav in ('script', 'form', 'link') if way == 'same' or code == 302]
POPUPS = next(n for n, case in enumerate(CASES) if case['open'] == 'popup')


class State:
    def __init__(self):
        self.lines, self.last, self.signed_in, self.failed = [], time.monotonic(), [], None
        self.finished, self.press = False, None


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body='', location=None, cookies=(), kind='text/html'):
        data = body.encode()
        self.send_response(status)
        for name, value in [('Content-Type', kind), ('Cache-Control', 'no-store'), ('Content-Length', str(len(data)))]:
            self.send_header(name, value)
        for cookie in cookies:
            self.send_header('Set-Cookie', cookie + '; Path=/')
        if location:
            self.send_header('Location', location)
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        self.answer(self.rfile.read(int(self.headers.get('Content-Length') or 0)).decode())

    def do_GET(self):
        self.answer('')

    def answer(self, body):
        state, port = self.server.state, self.server.server_port
        host = (self.headers.get('Host') or '').split(':')[0]
        host = host[:-len('.localhost')] if host.endswith('.localhost') else host
        parts = urlsplit(self.path)
        field = {k: v[0] for k, v in parse_qs(parts.query).items()}
        n = min(int(field['c']), len(CASES) - 1) if field.get('c', '').isdigit() else 0
        case, cookies = CASES[n], (self.headers.get('Cookie') or '').split('; ')
        if parts.path != '/session-of':
            state.last = time.monotonic()
            state.lines.append(f'{self.command} {host} {self.path[:60]} cookies={cookies}')

        def has(name):
            return f'{name}={n}' in cookies

        def page(name, problem='', cookies=()):
            facts = dict(case, n=n, page=name, problem=problem, next=f'/start?c={n + 1}' if n + 1 < len(CASES) else '/finished')
            self.reply(200, PAGES.replace('<script>', f'<script>const CASE = {json.dumps(facts)};', 1), cookies=cookies)

        def to(status, location, *cookies):
            self.reply(status, location=location, cookies=cookies)

        def refuse(why):
            state.failed = state.failed or f'case {n} {case} at {host}{parts.path}: {why}'
            page('problem', why)

        def at(host, path):
            return f'http://{host}.localhost:{port}{path}'

        where = (host, parts.path)
        if parts.path == '/sw.js':
            self.reply(200, SW, kind='text/javascript')
        elif where == ('app', '/start'):
            page('start', cookies=[f'state={n}; SameSite=Lax'])
        elif where == ('app', '/press'):
            self.reply(200)
            state.press = n
        elif where == ('app', '/session-of'):
            self.reply(200, 'yes' if has('session') else 'no')
        elif where == ('app', '/finished'):
            page('finished')
            state.finished = True
        elif where == ('access', '/enter'):
            to(302, at('id', f'/auth?c={n}'), f'way={n}; Domain=access.localhost; SameSite=Lax')
        elif where == ('id', '/auth') and 'verifier' not in field:
            to(302, f'/login?c={n}', f'pending={n}; SameSite=Lax')
        elif where == ('id', '/login'):
            page('login')
        elif where == ('id', '/check'):
            if not has('pending'):
                refuse('the cookie of the first visit is missing')
            elif case['login'] == 'post' and body != 'user=local':
                refuse('the form came without its body')
            else:
                to(case['code'], f'/verified?c={n}', f'known={n}; HttpOnly; SameSite=Lax')
        elif where == ('id', '/verified'):
            if (case['login'] == 'post' and case['code'] == 307) != (body == 'user=local'):
                refuse('the redirect of the form lost or kept its body')
            else:
                page('verified')
        elif where == ('id', '/auth'):
            if not has('known'):
                refuse('the provider does not know the user any more')
            elif len(field['verifier']) != VERIFIER:
                refuse('the verifier is cut')
            else:
                to(case['code'], at('access', f'/back?c={n}&code=ok-{n}'))
        elif where in (('access', '/back'), ('team.access', '/on')):
            if not has('way'):
                refuse('the cookie of the access page is missing')
            elif host == 'access':
                to(case['code'], at('team.access', f'/on?{parts.query}'))
            else:
                to(302, at('app', f'/callback?{parts.query}'))
        elif where == ('app', '/callback'):
            if not has('state') or field.get('code') != f'ok-{n}':
                refuse('not the sign-in that was begun')
            else:
                to(302, f'/done?c={n}', f'session={n}; HttpOnly; SameSite=Lax', f'shown={n}')
        elif where == ('app', '/done'):
            if not has('session'):
                refuse('the application has no session')
            else:
                state.signed_in.append(n)
                page('done')
        else:
            self.reply(404)


class Desktop:
    """The browser driven by a script on its standard way in, `ui-session`."""

    def __init__(self, browser, first):
        self.browser, self.first = str(Path(browser).resolve()), first
        self.folder = tempfile.TemporaryDirectory(prefix='rh-sign-in-')

    def start(self, url):
        folder = Path(self.folder.name)
        script = [f'open {url}']
        # (A wait ends after 20 seconds; the server keeps the time.)
        if self.first < POPUPS:
            script += [f'wait-eval document.title press-{POPUPS}'] * 30
        for n in range(max(self.first, POPUPS), len(CASES)):
            script += [f'wait-eval document.title press-{n}', 'click 60 60']
        (folder / 'script').write_text('\n'.join(script + ['wait 3600', '']))
        env = dict(os.environ, RABBITHOLE_PROFILE=str(folder / 'profile'), RH_DISK_CACHE='0', RH_AUDIO='null')
        self.out = open(folder / 'out', 'w+', encoding='utf-8', errors='replace')
        self.child = subprocess.Popen([self.browser, 'ui-session', str(folder / 'script')], stdin=subprocess.DEVNULL, stdout=self.out, stderr=self.out, env=env)

    def press(self):
        pass

    def alive(self):
        return self.child.poll() is None

    def stop(self):
        self.child.kill()
        self.child.wait()
        self.out.seek(0)
        said = self.out.read()
        self.out.close()
        try:
            self.folder.cleanup()
        except OSError:
            pass  # A renderer may still be ending.
        return said


class Phone:
    def __init__(self, serial, package, port):
        self.adb, self.package, self.port = ['adb', '-s', serial], package, port

    def run(self, *args):
        return subprocess.run([*self.adb, *args], check=True, capture_output=True, text=True).stdout

    def start(self, url):
        self.run('reverse', f'tcp:{self.port}', f'tcp:{self.port}')
        width, height = map(int, re.findall(r'(\d+)x(\d+)', self.run('shell', 'wm', 'size'))[-1])
        self.middle = str(width // 2), str(height // 2)
        # The activity is named: the preview's filter for web links has no
        # DEFAULT category, so before Android 13 no implicit intent finds it.
        activity = 'PreviewActivity' if self.package.endswith('.preview') else 'MainActivity'
        said = self.run('shell', 'am', 'start', '-a', 'android.intent.action.VIEW', '-d', url,
                        '-n', f'{self.package}/dev.i234.rabbithole.{activity}')
        if 'Error' in said:
            sys.exit(said)

    def press(self):
        time.sleep(0.7)
        self.run('shell', 'input', 'tap', *self.middle)

    def alive(self):
        return True

    def stop(self):
        self.run('reverse', '--remove', f'tcp:{self.port}')
        return ''


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument('--browser', help='the executable to check')
    target.add_argument('--phone', metavar='SERIAL', help='the phone to check, by its adb serial')
    parser.add_argument('--package', default='dev.i234.rabbithole')
    parser.add_argument('--first', type=int, default=0, help='begin with this case')
    options = parser.parse_args()
    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.daemon_threads, server.state = True, State()
    state = server.state
    threading.Thread(target=server.serve_forever, daemon=True).start()
    device = Desktop(options.browser, options.first) if options.browser else Phone(options.phone, options.package, server.server_port)
    begun = time.monotonic()
    device.start(f'http://app.localhost:{server.server_port}/start?c={options.first}')
    problem = None
    while not state.finished and not problem:
        time.sleep(0.05)
        if state.press is not None:
            state.press = None
            device.press()
        if state.failed:
            problem = state.failed
        elif time.monotonic() - state.last > 45:
            at = options.first + len(state.signed_in)
            problem = f'case {at} {CASES[min(at, len(CASES) - 1)]}: nothing more came'
        elif not device.alive():
            problem = 'the browser ended'
    said = device.stop()
    server.shutdown()
    wanted = list(range(options.first, len(CASES)))
    if not problem and state.signed_in != wanted:
        problem = f'signed in: {state.signed_in}'
    if problem:
        print('\n'.join(state.lines[-25:] + said.splitlines()[-25:]))
        print(f'FAILED after {len(state.signed_in)} of {len(wanted)} sign-ins: {problem}')
        return 1
    print(f'{len(wanted)} sign-ins through three sites passed in {time.monotonic() - begun:.0f} s')
    return 0


if __name__ == '__main__':
    sys.exit(main())
