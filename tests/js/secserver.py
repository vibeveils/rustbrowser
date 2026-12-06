"""Test server for the JavaScript security checks.

Serves tests/js/sec/*.html and a few API routes with specific CORS behaviour.
The same server is reachable as http://127.0.0.1:PORT and http://localhost:PORT,
which are different origins.

usage: python3 tests/js/secserver.py [port]
"""
import http.server, os, sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'sec')
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 9300


class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, code=200, body=b'', ctype='text/plain', headers=()):
        self.send_response(code)
        self.send_header('Content-Type', ctype)
        self.send_header('Content-Length', str(len(body)))
        for k, v in headers:
            self.send_header(k, v)
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(body)

    def do_OPTIONS(self):
        if self.path.startswith('/api/preflight'):
            self.reply(204, headers=[('Access-Control-Allow-Origin', self.headers.get('Origin', '')),
                                     ('Access-Control-Allow-Methods', 'GET, PUT'),
                                     ('Access-Control-Allow-Headers', 'x-test')])
        else:
            self.reply(204)

    def do_PUT(self):
        if self.path.startswith('/api/preflight'):
            self.reply(200, b'preflight-ok', headers=[('Access-Control-Allow-Origin', self.headers.get('Origin', ''))])
        else:
            self.reply(200, b'put-done')

    def do_POST(self):
        self.do_GET()

    def do_GET(self):
        p = self.path.split('?')[0]
        if p == '/api/nocors':
            self.reply(200, b'secret-data')
        elif p == '/api/cors':
            self.reply(200, b'cors-ok', headers=[('Access-Control-Allow-Origin', '*')])
        elif p == '/api/echo-cookie':
            self.reply(200, (self.headers.get('Cookie') or '').encode(), headers=[('Access-Control-Allow-Origin', '*')])
        elif p == '/api/headers':
            self.reply(200, b'ok', headers=[('Access-Control-Allow-Origin', '*'), ('X-Secret', 'hidden'), ('X-Exposed', 'visible'), ('Access-Control-Expose-Headers', 'X-Exposed')])
        else:
            f = os.path.join(ROOT, p.lstrip('/') or 'index.html')
            if not os.path.isfile(f):
                return self.reply(404, b'not found')
            body = open(f, 'rb').read()
            extra = []
            if p.endswith('sec.html'):
                extra = [('Set-Cookie', 'sid=secret; HttpOnly; Path=/'), ('Set-Cookie', 'vis=1; Path=/')]
            self.reply(200, body, 'text/html; charset=utf-8', extra)


http.server.ThreadingHTTPServer(('0.0.0.0', PORT), H).serve_forever()
